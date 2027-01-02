//! One pass over `sessions/`, in the FIXED net order (`cc-watchdog.ts` `sweep`, `:3874-4141`, and
//! `classifySession`). This file is the only place that order is written; plan 3.7 names it the guardrail.
//!
//! Per record, a kept, paired session visits, in order:
//!   plan verification → pending done → retire → (counted) → idle provisional → resolved plan picker →
//!   interrupt → pending approval → idle reap → title repair → reseal → pending update → heartbeat.
//! A net that takes the session ("corrected" or "pending") makes every later net stand down for this
//! sweep: its rewrite made the in-memory snapshot stale. Any `revoked` answer ends the sweep at once.
//!
//! A dead session gets a blob-less `op:end` (the relay's hard delete) and its file removed; a 24 h-stale one
//! gets a best-effort end and is removed whatever the answer; a malformed one is removed silently. No
//! resurrection: while the courier still has a frame of a dead session in flight, the end waits a sweep.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::agents::antigravity::hook::Surface;
use crate::agents::cursor::UNKNOWN_OWNER_PID;
use crate::base::clock::UnixMillis;
use crate::base::config::PairingId;
use crate::base::procs::{self, Pid};
use crate::outbox::courier::ResolveState;
use crate::session::SessionId;
use crate::session::marker::{forget_devin_grants, forget_muse_ask_lock};
use crate::session::record::Record;

use super::envelope;
use super::nets::{self, Fix, Retire, heartbeat::BeatKind};
use super::post::{self, PostOutcome};
use super::record_cache::RecordCache;
use super::run::{Cycle, HelperEnv, HelperState};

/// A session file older than this is abandoned (`SESSION_STALE_MS`, the server's plausibility window).
pub const SESSION_STALE_MS: i64 = 86_400_000;

/// A record file is a few KB, at most two 262,144-code-point texts; anything bigger is not read.
pub const RECORD_READ_LIMIT: usize = 4 * 1024 * 1024 + 64 * 1024;

/// `SweepResult`. `Revoked`: a POST came back 404/410 THIS sweep (one gone strike, gated in `run`).
/// Otherwise how many session files remain (the idle clock) and whether any POST landed 2xx (proof the
/// pairing is alive, which clears a stray strike).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepResult {
    Revoked,
    Done { remaining: usize, delivered: bool },
}

/// `SessionVerdict` (`classifySession`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Alive: leave it for the next sweep (and run the nets).
    Keep,
    /// The owner process is gone: POST an `op:end`, then delete.
    End,
    /// A valid record aged past 24 h: a best-effort end, then delete regardless.
    Stale,
    /// Malformed or un-ageable: delete, nothing to POST.
    Delete,
}

/// `classifySession`: the per-file decision, in TypeScript's check order (malformed → Codex retired marker
/// BEFORE staleness → 24 h stale → Antigravity CLI keep → owner pid, a Codex `tuiPid` winning).
pub fn classify_session(
    record: Option<&Record>,
    now: UnixMillis,
    alive: &dyn Fn(Pid) -> bool,
) -> Verdict {
    let Some(record) = record else {
        return Verdict::Delete;
    };
    let Some(pid) = record.number_field("pid") else {
        return Verdict::Delete;
    };
    let Some(ts) = record.number_field("ts") else {
        return Verdict::Delete;
    };
    let codex = record.agent_literal() == Some("codex");
    // A retired Codex marker is not a session: it reserves the exact interactive owner from discovery
    // while that TUI lives, then is quietly deleted. A real hook rebuilds the record whole.
    if codex && record.retired_at().is_some() {
        return match record.number_field("tuiPid") {
            Some(tui) if pid_alive(tui, alive) => Verdict::Keep,
            _ => Verdict::Delete,
        };
    }
    if f64_of(now.0) - ts > f64_of(SESSION_STALE_MS) {
        return Verdict::Stale;
    }
    // An `agy` CLI conversation outlives its process: a phone reply resumes it headless. Kept until the
    // idle-done retire; never ended (an end deletes the record and every message queued for it).
    if record.agent_literal() == Some("antigravity")
        && Surface::of(record.transcript()) == Some(Surface::Cli)
    {
        return Verdict::Keep;
    }
    // A Muse whose process nobody found (pid 1: on Windows never a process) is not a dead one. The idle clocks
    // end such a row.
    if record.agent_literal() == Some("muse") && record.pid() == Some(UNKNOWN_OWNER_PID) {
        return Verdict::Keep;
    }
    // A precision-correlated Codex TUI owns the session; its app-server pid is no evidence.
    let owner = if codex {
        record.number_field("tuiPid").unwrap_or(pid)
    } else {
        pid
    };
    if pid_alive(owner, alive) {
        Verdict::Keep
    } else {
        Verdict::End
    }
}

/// `kill(pid, 0)` on a JavaScript number: a non-integer, non-positive or out-of-range pid is not alive.
fn pid_alive(pid: f64, alive: &dyn Fn(Pid) -> bool) -> bool {
    Pid::from_f64(pid).is_some_and(alive)
}

/// One `*.json` file of the listing.
#[derive(Debug)]
struct Entry {
    path: PathBuf,
    /// `None` for a file name no session id can have (`.json` alone): such a file is still reaped
    /// locally when it is not a live record, but no POST can name it.
    id: Option<SessionId>,
    record: Option<Rc<Record>>,
}

/// The sessions directory's names, in `readdir` order. `None` when it does not exist yet.
fn list_names(dir: &Path) -> Option<Vec<String>> {
    let read = std::fs::read_dir(dir).ok()?;
    Some(
        read.filter_map(|e| e.ok().and_then(|e| e.file_name().into_string().ok()))
            .collect(),
    )
}

fn read_entry(records: &mut RecordCache, dir: &Path, name: &str) -> Option<Entry> {
    let stem = name.strip_suffix(".json")?;
    let path = dir.join(name);
    let record = records.read(dir, name);
    Some(Entry {
        id: SessionId::parse(stem),
        path,
        record,
    })
}

/// The unpaired sweep: no key to send with, so nothing is sent. Live records are counted, dead, stale and
/// malformed ones are removed locally, stale `.hold` markers are pruned, and a stranded Antigravity reply
/// is still resumed.
pub async fn sweep_unpaired(env: &HelperEnv, state: &mut HelperState) -> SweepResult {
    let dir = env.paths.sessions_dir();
    let Some(names) = list_names(&dir) else {
        return SweepResult::Done {
            remaining: 0,
            delivered: false,
        };
    };
    let now = env.now();
    // Unpaired: nothing is resolved, so the courier has nothing to say.
    nets::hold_prune::prune_stale_holds(
        env,
        None,
        &|_| ResolveState::Idle,
        &mut state.hold_resolves,
        &dir,
        &names,
    )
    .await;
    nets::pending_done::prune_orphans(&dir, &names);
    let mut remaining = 0;
    let mut listed = HashSet::new();
    for name in &names {
        let Some(entry) = read_entry(&mut state.records, &dir, name) else {
            continue;
        };
        if let Some(id) = &entry.id {
            listed.insert(id.clone());
        }
        let verdict = classify_session(entry.record.as_deref(), now, &procs::alive);
        if verdict == Verdict::Keep {
            if let (Some(id), Some(record)) = (&entry.id, &entry.record)
                && !is_retired_marker(record)
                && record.agent_literal() == Some("antigravity")
            {
                super::replies::resume_stranded_replies(env, None, &dir, id, record).await;
            }
            remaining += 1;
            continue;
        }
        remove_session(state, &entry);
    }
    state.prune_to(&listed);
    state.records.retain_listed(&names);
    SweepResult::Done {
        remaining,
        delivered: false,
    }
}

/// [`sweep_paired`], after the rows an app could not draw so far were put where they belong: one whose app has
/// just said that it knows the agent goes out with this very sweep. Those that still wait keep the helper alive.
pub async fn sweep_with_waiting(cx: &mut Cycle<'_>) -> SweepResult {
    let waiting = cx.state.waiting.sync(
        &cx.env.paths,
        &cx.config.pairing_id,
        cx.env.now(),
        &procs::alive,
        &mut cx.state.records,
    );
    match sweep_paired(cx).await {
        SweepResult::Done {
            remaining,
            delivered,
        } => SweepResult::Done {
            remaining: remaining + waiting,
            delivered,
        },
        SweepResult::Revoked => SweepResult::Revoked,
    }
}

/// The paired sweep, every net in the fixed order.
#[expect(
    clippy::too_many_lines,
    reason = "one pass in TypeScript's order, top to bottom, so the order can be checked against the source"
)]
pub async fn sweep_paired(cx: &mut Cycle<'_>) -> SweepResult {
    let dir = cx.env.paths.sessions_dir();
    let Some(names) = list_names(&dir) else {
        return SweepResult::Done {
            remaining: 0,
            delivered: false,
        };
    };
    let now = cx.env.now();
    // Housekeeping FIRST, off the listing we already have: retire the `.hold` markers of hooks killed
    // before their `finally` could compare-and-clear (each dead holder's card resolve awaited, one POST
    // like the nets below; only after a killed hook), and the done-debt counters of records now gone.
    let courier = cx.courier;
    nets::hold_prune::prune_stale_holds(
        cx.env,
        Some(cx.config),
        &|request_id| courier.resolve_state(request_id),
        &mut cx.state.hold_resolves,
        &dir,
        &names,
    )
    .await;
    nets::pending_done::prune_orphans(&dir, &names);
    let mut remaining = 0;
    let mut delivered = false;
    // The one-shot greet beat for a pairing this helper has not yet fed. Claimed only on DELIVERY.
    let mut greet_delivered = false;
    let mut greets_owed = HashSet::new();
    // `approvals on|off` since the last beat: one working session's beat tells the relay, in its header. What a
    // helper finds at its start goes out with its greet.
    let paused = crate::base::fsx::flag_exists(&cx.env.paths.no_hold());
    let mut flip_untold = *cx.state.paused_told.get_or_insert(paused) != paused;
    let lan_config = post::lan_keyed(cx).then_some(cx.config);
    // Re-armed below by any kept Cursor session: the question tick runs only while one is live.
    cx.state.cursor_questions.live = false;
    // A LAN hint the worker has never received for this listener: re-asked per session (one POST).
    let mut listed = HashSet::new();
    for name in &names {
        // D30: a LAN command that arrived meanwhile is served between records, not after the whole sweep
        // (TypeScript's LAN sink drains concurrently with it).
        super::run::serve_pushed_commands(cx).await;
        let Some(entry) = read_entry(&mut cx.state.records, &dir, name) else {
            continue;
        };
        if let Some(id) = &entry.id {
            listed.insert(id.clone());
        }
        let verdict = classify_session(entry.record.as_deref(), now, &procs::alive);
        let (Some(id), Some(record)) = (&entry.id, &entry.record) else {
            // No usable id or no record: never kept (a kept record has an id by construction), so this is
            // the silent local delete.
            if verdict == Verdict::Keep {
                remaining += 1;
            } else {
                remove_session(cx.state, &entry);
            }
            continue;
        };
        if verdict == Verdict::Keep {
            // A live retired-owner marker is bookkeeping, not a session: keep the helper resident so
            // discovery stays suppressed, but run no net against it.
            if is_retired_marker(record) {
                remaining += 1;
                continue;
            }
            if record.agent_literal() == Some("antigravity") {
                super::replies::resume_stranded_replies(cx.env, Some(&mut *cx), &dir, id, record)
                    .await;
            }
            if record.agent_literal() == Some("cursor") {
                cx.state.cursor_questions.live = true;
            }
            let greet_due = cx.state.greet.due(&cx.config.pairing_id, id);
            let kept = keep(
                cx,
                &entry.path,
                id,
                record,
                now,
                greet_due || flip_untold,
                lan_config.is_some(),
            )
            .await;
            match kept {
                Kept::Revoked => return SweepResult::Revoked,
                Kept::Removed { delivered: d } => delivered |= d,
                Kept::Counted {
                    delivered: d,
                    greeted,
                    greet_owed,
                } => {
                    remaining += 1;
                    delivered |= d;
                    greet_delivered |= greeted;
                    if d && flip_untold {
                        flip_untold = false;
                        cx.state.paused_told = Some(paused);
                    }
                    if greet_owed && greet_due {
                        greets_owed.insert(id.clone());
                    }
                }
            }
            continue;
        }
        // NO RESURRECTION: while the courier has a frame of this session waiting or in flight, that frame
        // would land after the hard delete and recreate a phantom. The end waits for the next sweep.
        if matches!(verdict, Verdict::End | Verdict::Stale) && cx.courier.owns(id) {
            remaining += 1;
            continue;
        }
        if verdict == Verdict::End {
            // Delivered gates deletion: a 401/500 keeps the file for the next sweep.
            let end = envelope::end(id, now, Some(record), None);
            let (outcome, detail) = post::post_event(cx, end, post::POST_TIMEOUT).await;
            if record.provisional() {
                cx.env.trace(&nets::ProvisionalEndTrace::new(
                    id, "reap", outcome, &detail,
                ));
            }
            match outcome {
                PostOutcome::Revoked => return SweepResult::Revoked,
                PostOutcome::Failed => {
                    remaining += 1;
                    continue;
                }
                PostOutcome::Delivered => delivered = true,
            }
        }
        if verdict == Verdict::Stale {
            // The staleness cap exists to STOP retrying: a failed end still deletes. A revoke still bails.
            let end = envelope::end(id, now, Some(record), None);
            match post::post_event(cx, end, post::POST_TIMEOUT).await.0 {
                PostOutcome::Revoked => return SweepResult::Revoked,
                PostOutcome::Delivered => delivered = true,
                PostOutcome::Failed => {}
            }
        }
        // D30: and once more right before the file goes, so a command that arrived during this record's own
        // end POST still finds the session (TypeScript's concurrent drain sees it until the unlink).
        super::run::serve_pushed_commands(cx).await;
        remove_session(cx.state, &entry);
    }
    cx.state
        .greet
        .settle(&cx.config.pairing_id, greet_delivered, greets_owed);
    cx.state.prune_to(&listed);
    cx.state.records.retain_listed(&names);
    SweepResult::Done {
        remaining,
        delivered,
    }
}

/// What the kept-record nets did with one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    Revoked,
    /// The retire net deleted the record or replaced it with an invisible owner marker: not counted.
    Removed {
        delivered: bool,
    },
    Counted {
        delivered: bool,
        greeted: bool,
        /// The greet was due and did not land: held off by a delay, or its POST failed ([`GreetLedger`]).
        greet_owed: bool,
    },
}

/// The one-shot greet beat (`greetedPairingId`): after a restart or a re-pair, every session the helper
/// keeps gets one beat, so the phone hears from this process. Claimed for the pairing on the first sweep
/// that DELIVERS a greet; with no sessions it stays unclaimed and the first session to appear gets it.
///
/// A greet can be due and still not land in a sweep: the hook that just wrote the record may still be
/// sending its own frame (`record_written_recently`), the courier may still own the session, or the POST
/// may fail (timeout, 5xx, no relay). Each of those is per record, so in the sweep that claims the pairing
/// one session can be greeted while another is not. That one stays owed until its greet lands (NOM-346:
/// the claim used to be the whole story, and that session was never greeted). A delivered stale or
/// waiting beat carries the same blob and settles it too. A record with nothing to send (no blob, another
/// pairing's) is not owed, so no record lists the outbox every sweep for ever (NOM-246). A session that
/// appears after the claim takes no greet, as before: its hook sends its own frame.
#[derive(Debug, Default)]
pub struct GreetLedger {
    claimed: Option<PairingId>,
    /// BOUND: the sessions still owed after the latest sweep, a subset of its listing.
    owed: HashSet<SessionId>,
}

impl GreetLedger {
    /// Does `id` still take a greet under `pairing`?
    pub fn due(&self, pairing: &PairingId, id: &SessionId) -> bool {
        self.claimed.as_ref() != Some(pairing) || self.owed.contains(id)
    }

    /// End of a sweep: `delivered` = a greet landed; `owed` = the sessions whose greet was due and did not
    /// land. Once claimed, only owed sessions are due, so `owed` is always a subset of the old set: a
    /// session greeted, gone or no longer greetable leaves it.
    pub fn settle(&mut self, pairing: &PairingId, delivered: bool, owed: HashSet<SessionId>) {
        if delivered && self.claimed.as_ref() != Some(pairing) {
            self.claimed = Some(pairing.clone());
        }
        self.owed = owed;
    }
}

/// A kept, paired record through every net, in the fixed order.
#[expect(
    clippy::too_many_lines,
    reason = "the fixed net order reads top to bottom in ONE place on purpose (plan 3.7: the order is the guardrail)"
)]
async fn keep(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
    greet_due: bool,
    lan_keyed: bool,
) -> Kept {
    let mut delivered = false;
    // Long-lived Plan verification runs before the done-debt net: a killed Stop may have left a
    // donePending record whose terminal state is exactly what still needs classifying.
    match nets::plan_picker::correct_verification(cx, path, id, record).await {
        Fix::Revoked => return Kept::Revoked,
        // The snapshot is stale after any correction; no competing net may use it.
        Fix::Corrected => {
            return Kept::Counted {
                delivered: true,
                greeted: false,
                greet_owed: false,
            };
        }
        Fix::Pending => {
            return Kept::Counted {
                delivered: false,
                greeted: false,
                greet_owed: false,
            };
        }
        Fix::Uncorrected => {}
    }
    // Undelivered-done reconcile before everything else: until that debt is settled the worker's view is
    // a stale "update", so no other net's decision is meaningful. Handling it owns the session.
    let pending_done = nets::pending_done::correct(cx, path, id, record, now).await;
    match pending_done {
        Fix::Revoked => return Kept::Revoked,
        Fix::Corrected => delivered = true,
        Fix::Pending | Fix::Uncorrected => {}
    }
    let pending_done_handled = matches!(pending_done, Fix::Corrected | Fix::Pending);
    // Idle-done RETIRE: a terminal row whose last real event is > 1 h 15 min old gets a blob-less end.
    if !pending_done_handled && !cx.courier.owns(id) {
        match nets::retire::retire_done_stale(cx, path, id, record, now).await {
            Retire::Revoked => return Kept::Revoked,
            Retire::Skip => {}
            Retire::Retired => return Kept::Removed { delivered: true },
            Retire::RetiredOffline => return Kept::Removed { delivered },
        }
    }
    if pending_done_handled {
        return Kept::Counted {
            delivered,
            greeted: false,
            greet_owed: false,
        };
    }
    // Idle-provisional corrective FIRST: a discovery row advertised working whose TUI went idle gets its
    // one done before anything could heartbeat the stale working blob.
    let idle_fix = nets::provisional::correct_idle_provisional(cx, path, id, record).await;
    match idle_fix {
        Fix::Revoked => return Kept::Revoked,
        Fix::Corrected => delivered = true,
        Fix::Pending | Fix::Uncorrected => {}
    }
    // A Stop/notify-classified Codex Plan picker stays needsAttention until the rollout proves the Mac
    // answered it.
    let plan = nets::plan_picker::correct_resolved(cx, path, id, record).await;
    if plan == Fix::Revoked {
        return Kept::Revoked;
    }
    if plan == Fix::Corrected {
        delivered = true;
    }
    let plan_handled = matches!(plan, Fix::Corrected | Fix::Pending);
    // Ordering is the guardrail: the interrupt net next. Corrected OR pending both own the session.
    let interrupt = if plan_handled {
        Fix::Uncorrected
    } else {
        nets::interrupt::correct(cx, path, id, record, now).await
    };
    match interrupt {
        Fix::Revoked => return Kept::Revoked,
        Fix::Corrected => delivered = true,
        Fix::Pending | Fix::Uncorrected => {}
    }
    let interrupt_handled = matches!(interrupt, Fix::Corrected | Fix::Pending);
    // Pending-approval backstop: re-raises needsAttention for a DROPPED Codex PermissionRequest.
    let mut flagged_attention = false;
    if !plan_handled && !interrupt_handled {
        match nets::pending_approval::correct(cx, path, id, record, now).await {
            Fix::Revoked => return Kept::Revoked,
            Fix::Corrected => {
                delivered = true;
                flagged_attention = true;
            }
            Fix::Pending | Fix::Uncorrected => {}
        }
    }
    let idle_corrected = idle_fix == Fix::Corrected;
    // Idle-session reap: only if no earlier net finished the turn this sweep.
    let mut reaped = false;
    if !idle_corrected && !plan_handled && !interrupt_handled && !flagged_attention {
        match nets::idle_reap::correct_idle(cx, path, id, record, now).await {
            Fix::Revoked => return Kept::Revoked,
            Fix::Corrected => {
                reaped = true;
                delivered = true;
            }
            Fix::Pending => reaped = true,
            Fix::Uncorrected => {}
        }
    }
    // Codex title repair: only when nothing else corrected this sweep.
    let mut repaired_title = false;
    if !idle_corrected && !plan_handled && !interrupt_handled && !flagged_attention && !reaped {
        match nets::title_repair::repair_title(cx, path, id, record).await {
            Fix::Revoked => return Kept::Revoked,
            Fix::Corrected => {
                delivered = true;
                repaired_title = true;
            }
            Fix::Pending | Fix::Uncorrected => {}
        }
    }
    let net_owned = idle_corrected
        || plan_handled
        || interrupt_handled
        || flagged_attention
        || reaped
        || repaired_title;
    // A resend IS this sweep's beat (it carries the same blob), so the heartbeat stands down after one.
    let mut resent = false;
    // Re-pair reseal, before the debt net (which cannot send an old-key blob).
    if !net_owned {
        let reseal = nets::reseal::reseal_for_pairing(cx, path, id, record, now).await;
        match reseal {
            Fix::Revoked => return Kept::Revoked,
            Fix::Corrected => delivered = true,
            Fix::Pending | Fix::Uncorrected => {}
        }
        resent = matches!(reseal, Fix::Corrected | Fix::Pending);
    }
    if !net_owned && !resent {
        let update = nets::pending_update::correct(cx, path, id, record, now).await;
        match update {
            Fix::Revoked => return Kept::Revoked,
            Fix::Corrected => delivered = true,
            Fix::Pending | Fix::Uncorrected => {}
        }
        resent = matches!(update, Fix::Corrected | Fix::Pending);
    }
    // D38: the greet stands down while the courier still owns this session (a greet that beats the
    // courier's frame makes the relay drop that frame as stale); it is retried at the next sweep. The
    // owner check lists `outbox/`, so it is asked only when this record could take a greet at all: the
    // greet flag reaches the beat through that same predicate alone, and a done row never greets, yet an
    // unclaimed greet left every record listing the outbox on every sweep (NOM-246).
    let owned = net_owned || resent;
    // D38, refined: nor while the hook that just wrote this record is still on its way to sending its own
    // frame (`record_written_recently`: the gap between the record write and the frame write).
    let wants_greet = (greet_due || cx.services.lan_hint_due(lan_keyed.then_some(cx.config)))
        && nets::heartbeat::should_greet_heartbeat(record, now, true, owned);
    let held_off = wants_greet
        && (nets::heartbeat::record_written_recently(path) || nets::courier_owns_now(cx, id));
    let greet = wants_greet && !held_off;
    let kind = nets::heartbeat::heartbeat_kind_with(
        record,
        now,
        cx.state.heartbeat_at.get(id).copied(),
        cx.state.waiting_beat_at,
        owned,
        greet,
        nets::heartbeat::waiting_interval_ms(cx.env.seams.time_scale),
    );
    let mut greeted = false;
    let beat = nets::heartbeat::beat(cx, id, record, now, kind).await;
    match beat {
        nets::heartbeat::Beat::Revoked => return Kept::Revoked,
        nets::heartbeat::Beat::Delivered => {
            cx.state.heartbeat_at.insert(id.clone(), now);
            if kind == BeatKind::Waiting {
                cx.state.waiting_beat_at = Some(now);
            }
            greeted = kind == BeatKind::Greet;
            delivered = true;
        }
        nets::heartbeat::Beat::NotSent | nets::heartbeat::Beat::Failed => {}
    }
    Kept::Counted {
        delivered,
        greeted,
        // Owed when its greet did not land: its POST failed, or it was held off and no other beat (stale,
        // waiting: the same blob) landed instead.
        greet_owed: greet_due
            && wants_greet
            && match beat {
                nets::heartbeat::Beat::Failed => true,
                nets::heartbeat::Beat::NotSent => held_off,
                nets::heartbeat::Beat::Delivered | nets::heartbeat::Beat::Revoked => false,
            },
    }
}

/// A live Codex retired-owner marker (`agent === "codex"` with a finite `retiredAt`).
fn is_retired_marker(record: &Record) -> bool {
    record.agent_literal() == Some("codex") && record.retired_at().is_some()
}

/// The delete path: drop the session's throttle and retry memory, unlink, forget its Devin grants.
fn remove_session(state: &mut HelperState, entry: &Entry) {
    if let Some(id) = &entry.id {
        state.heartbeat_at.remove(id);
        state.clear_done_attempts(id);
    }
    // Already gone (raced with another sweep or a SessionEnd hook) is fine.
    let _ = std::fs::remove_file(&entry.path);
    forget_devin_grants(&entry.path);
    forget_muse_ask_lock(&entry.path);
}

#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far inside f64's exact integer range"
)]
fn f64_of(ms: i64) -> f64 {
    ms as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(json: &str) -> Record {
        Record::parse(json).unwrap()
    }

    #[test]
    fn the_reap_verdict_matrix() {
        let now = UnixMillis(100_000_000);
        let live = |p: Pid| p.0 == 7;
        assert_eq!(classify_session(None, now, &live), Verdict::Delete);
        assert_eq!(
            classify_session(Some(&rec(r#"{"ts":1}"#)), now, &live),
            Verdict::Delete
        );
        assert_eq!(
            classify_session(Some(&rec(r#"{"pid":7}"#)), now, &live),
            Verdict::Delete
        );
        assert_eq!(
            classify_session(Some(&rec(r#"{"pid":7,"ts":99999999}"#)), now, &live),
            Verdict::Keep
        );
        assert_eq!(
            classify_session(Some(&rec(r#"{"pid":8,"ts":99999999}"#)), now, &live),
            Verdict::End
        );
        assert_eq!(
            classify_session(Some(&rec(r#"{"pid":7,"ts":1}"#)), now, &live),
            Verdict::Stale,
            "staleness is checked before liveness"
        );
        // Codex: the TUI pid wins; a retired marker is judged by its TUI alone, before staleness.
        assert_eq!(
            classify_session(
                Some(&rec(
                    r#"{"pid":7,"ts":99999999,"agent":"codex","tuiPid":8}"#
                )),
                now,
                &live
            ),
            Verdict::End
        );
        assert_eq!(
            classify_session(
                Some(&rec(
                    r#"{"pid":8,"ts":1,"agent":"codex","tuiPid":7,"retiredAt":5}"#
                )),
                now,
                &live
            ),
            Verdict::Keep
        );
        assert_eq!(
            classify_session(
                Some(&rec(r#"{"pid":7,"ts":1,"agent":"codex","retiredAt":5}"#)),
                now,
                &live
            ),
            Verdict::Delete
        );
        // An agy CLI conversation outlives its process.
        assert_eq!(
            classify_session(
                Some(&rec(
                    r#"{"pid":8,"ts":99999999,"agent":"antigravity","transcript":"/h/.gemini/antigravity-cli/brain/x/t.jsonl"}"#
                )),
                now,
                &live
            ),
            Verdict::Keep
        );
    }

    /// NOM-346: in the sweep that claims the pairing, s2 is greeted and s1 is held off (its record still
    /// inside the hook's send window when it was checked, a moment before s2 crossed it). s1 must still be
    /// greeted later, and a session that appears after the claim must not be.
    #[test]
    fn a_greet_held_off_in_the_claiming_sweep_stays_owed_until_it_lands() {
        let pairing = PairingId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let other = PairingId::parse("fedcba9876543210fedcba9876543210").unwrap();
        let [s1, s2, s3] = ["s1", "s2", "s3"].map(|id| SessionId::parse(id).unwrap());
        let mut greet = GreetLedger::default();
        assert!(greet.due(&pairing, &s1) && greet.due(&pairing, &s2));

        // No greet landed (both held off): nothing is claimed, everyone is still due.
        greet.settle(&pairing, false, HashSet::from([s1.clone(), s2.clone()]));
        assert!(greet.due(&pairing, &s1) && greet.due(&pairing, &s3));

        // The claiming sweep: s2 greeted, s1 held off.
        greet.settle(&pairing, true, HashSet::from([s1.clone()]));
        assert!(
            greet.due(&pairing, &s1),
            "the held-off session is still owed its greet"
        );
        assert!(!greet.due(&pairing, &s2));
        assert!(
            !greet.due(&pairing, &s3),
            "a session that appears after the claim takes no greet"
        );

        // Held off again: still owed. Then greeted: owed no more.
        greet.settle(&pairing, false, HashSet::from([s1.clone()]));
        assert!(greet.due(&pairing, &s1));
        greet.settle(&pairing, true, HashSet::new());
        assert!(!greet.due(&pairing, &s1));

        // A re-pair greets every session again.
        assert!(greet.due(&other, &s1) && greet.due(&other, &s2));
    }

    /// The greet through the real sweep (`sweep_paired` → `keep`), against a scripted relay (NOM-346).
    #[cfg(unix)] // the helper test rig is Unix only (helper/run.rs)
    mod through_the_sweep {
        use super::super::*;
        use crate::helper::run::test_rig::Rig;
        use std::collections::HashMap;
        use std::io::{BufRead as _, BufReader, Read as _, Write as _};
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, SystemTime};

        /// One `POST /v1/cc/event` the relay saw: the session, whether it was the helper's
        /// (`x-cc-role: watchdog`), and the status it answered.
        type Post = (String, bool, u16);

        /// A fake relay on 127.0.0.1 (never the real one): answers each event POST with
        /// `answer(session, is_watchdog, nth POST of that session)`, everything else 200.
        fn relay(
            answer: impl Fn(&str, bool, usize) -> u16 + Send + 'static,
        ) -> (String, Arc<Mutex<Vec<Post>>>) {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let posts = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&posts);
            std::thread::spawn(move || {
                let mut nth: HashMap<String, usize> = HashMap::new();
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let (mut length, mut watchdog) = (0, false);
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        let header = header.trim().to_ascii_lowercase();
                        if header.is_empty() {
                            break;
                        }
                        if let Some(v) = header.strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap();
                        }
                        watchdog |= header == "x-cc-role: watchdog";
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let status = if line.starts_with("POST /v1/cc/event ") {
                        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        let session = json["sessionId"].as_str().unwrap().to_owned();
                        let n = nth.entry(session.clone()).or_default();
                        *n += 1;
                        let status = answer(&session, watchdog, *n);
                        seen.lock().unwrap().push((session, watchdog, status));
                        status
                    } else {
                        200
                    };
                    let reply = if status == 200 {
                        r#"{"ok":true}"#
                    } else {
                        "{}"
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                }
            });
            (url, posts)
        }

        /// A live, paired, working record whose file was last written `age` ago (past the hook's send
        /// window unless `age` is short).
        fn record(rig: &Rig, id: &str, age: Duration, extra: &serde_json::Value) {
            let mut json = serde_json::json!({
                "pid": std::process::id(), "ts": rig.env.now().0, "lastEvent": "working", "op": "update",
                "prio": 0, "sentDone": false, "blob": "sealed", "pairingId": rig.config.pairing_id.as_str(),
            });
            for (k, v) in extra.as_object().unwrap() {
                json[k] = v.clone();
            }
            rig.record(id, &json);
            let file = std::fs::File::options()
                .write(true)
                .open(rig.sessions().join(format!("{id}.json")))
                .unwrap();
            file.set_modified(SystemTime::now() - age).unwrap();
        }

        const LONG_AGO: Duration = Duration::from_secs(60);

        fn sweep(rig: &Rig, state: &mut HelperState) {
            rig.cycle(state, async |cx| sweep_paired(cx).await);
        }

        /// The helper's (watchdog) POSTs per session, with their statuses.
        fn greets(posts: &Mutex<Vec<Post>>, id: &str) -> Vec<u16> {
            posts
                .lock()
                .unwrap()
                .iter()
                .filter(|(s, watchdog, _)| s == id && *watchdog)
                .map(|(_, _, status)| *status)
                .collect()
        }

        /// s1's greet POST fails in the sweep where s2's lands and claims the pairing: s1 is greeted on
        /// the next sweep, then neither again.
        #[test]
        fn a_greet_that_fails_in_the_claiming_sweep_lands_on_the_next() {
            let (url, posts) = relay(|session, _, nth| {
                if session == "s1" && nth == 1 {
                    500
                } else {
                    200
                }
            });
            let rig = Rig::with_url("greet-failed", &url);
            let mut state = HelperState::new();
            record(&rig, "s1", LONG_AGO, &serde_json::json!({}));
            record(&rig, "s2", LONG_AGO, &serde_json::json!({}));

            sweep(&rig, &mut state);
            assert_eq!(
                (greets(&posts, "s1"), greets(&posts, "s2")),
                (vec![500], vec![200])
            );
            sweep(&rig, &mut state);
            sweep(&rig, &mut state);
            assert_eq!(
                (greets(&posts, "s1"), greets(&posts, "s2")),
                (vec![500, 200], vec![200])
            );
        }

        /// s1 is held off because the courier owns it (a frame of it waits in outbox/) in the sweep where
        /// s2's greet claims the pairing; once the frame is gone, s1 is greeted. A session that went away
        /// leaves the owed set.
        #[test]
        fn a_courier_owned_hold_off_stays_owed_and_a_gone_session_leaves() {
            let (url, posts) = relay(|_, _, _| 200);
            let rig = Rig::with_url("greet-courier", &url);
            let mut state = HelperState::new();
            record(&rig, "s1", LONG_AGO, &serde_json::json!({}));
            record(&rig, "s2", LONG_AGO, &serde_json::json!({}));
            record(&rig, "s3", Duration::ZERO, &serde_json::json!({}));
            let body: &serde_json::value::RawValue = serde_json::from_str(
                r#"{"v":2,"sessionId":"s1","op":"update","prio":0,"ts":1,"blob":"b"}"#,
            )
            .unwrap();
            let frame = crate::outbox::frame::NewFrame {
                v: crate::outbox::frame::OUTBOX_FRAME_VERSION,
                session_id: "s1",
                op: crate::wire::envelope::Op::Update,
                prio: crate::wire::envelope::Prio::Normal,
                pairing_id: rig.config.pairing_id.as_str(),
                agent: "claude",
                event: "PreToolUse",
                version: "2.5.6",
                written_at: rig.env.now(),
                body,
            };
            crate::outbox::frame::write_outbox_frame(&rig.env.paths, &frame).unwrap();
            // The courier reads the pairing from disk before every batch. A pairing it cannot read yet
            // (mid-pairing) makes it leave the outbox alone, so s1's frame waits there for the whole
            // sweep. With a pairing it could send under, the courier's failed upload deletes the frame
            // (the debt nets take over) and the cycle can end with the upload in flight, leaving its
            // send lock behind for the next cycle's courier: both made this case flaky (NOM-346).
            std::fs::write(rig.env.paths.config(), "{}").unwrap();
            sweep(&rig, &mut state);
            assert_eq!(
                greets(&posts, "s1"),
                Vec::<u16>::new(),
                "held off while the courier owns it"
            );
            assert_eq!(greets(&posts, "s2"), vec![200]);
            assert_eq!(
                greets(&posts, "s3"),
                Vec::<u16>::new(),
                "held off: just written"
            );
            assert!(
                state
                    .greet
                    .due(&rig.config.pairing_id, &SessionId::parse("s3").unwrap())
            );

            // s3 goes away: it leaves the owed set. s1's frame goes: its greet lands.
            std::fs::remove_file(rig.sessions().join("s3.json")).unwrap();
            for entry in std::fs::read_dir(rig.env.paths.outbox_dir()).unwrap() {
                std::fs::remove_file(entry.unwrap().path()).unwrap();
            }
            sweep(&rig, &mut state);
            assert_eq!(greets(&posts, "s1"), vec![200]);
            assert!(
                !state
                    .greet
                    .due(&rig.config.pairing_id, &SessionId::parse("s3").unwrap())
            );
            sweep(&rig, &mut state);
            assert_eq!(
                (greets(&posts, "s1"), greets(&posts, "s2")),
                (vec![200], vec![200])
            );
        }

        /// A session held off (just written) whose waiting beat lands instead is settled: that beat
        /// carries the same blob a greet would.
        #[test]
        fn a_delivered_waiting_beat_settles_a_held_off_greet() {
            let (url, posts) = relay(|_, _, _| 200);
            let rig = Rig::with_url("greet-waiting", &url);
            let mut state = HelperState::new();
            record(&rig, "s2", LONG_AGO, &serde_json::json!({}));
            let parked = serde_json::json!({
                "lastEvent": "needsAttention", "prio": 1, "ts": rig.env.now().0 - 60_000,
            });
            record(&rig, "s1", Duration::ZERO, &parked);

            sweep(&rig, &mut state);
            assert_eq!(
                (greets(&posts, "s1"), greets(&posts, "s2")),
                (vec![200], vec![200])
            );
            assert!(
                !state
                    .greet
                    .due(&rig.config.pairing_id, &SessionId::parse("s1").unwrap())
            );
        }

        /// A record with nothing to send (no blob) is never owed: after the claim it is not due, so it
        /// does not ask for a greet (and list the outbox) on every sweep (NOM-246).
        #[test]
        fn a_record_with_nothing_to_send_is_not_owed() {
            let (url, posts) = relay(|_, _, _| 200);
            let rig = Rig::with_url("greet-no-blob", &url);
            let mut state = HelperState::new();
            record(&rig, "s1", LONG_AGO, &serde_json::json!({}));
            record(&rig, "bare", LONG_AGO, &serde_json::json!({"blob": null}));

            sweep(&rig, &mut state);
            assert_eq!(greets(&posts, "s1"), vec![200]);
            assert_eq!(greets(&posts, "bare"), Vec::<u16>::new());
            assert!(
                !state
                    .greet
                    .due(&rig.config.pairing_id, &SessionId::parse("bare").unwrap())
            );
        }
    }

    #[test]
    fn classify_session_vectors() {
        let mut seen = 0;
        for row in crate::crypto::vectors::rows("ledger-watchdog-gates.json") {
            let name = crate::crypto::vectors::str_at(&row, "/name");
            if !name.starts_with("classifySession") {
                continue;
            }
            let input = &row["input"];
            let record = Record::parse(&input["record"].to_string());
            #[expect(
                clippy::cast_possible_truncation,
                reason = "vector clocks are integral epoch ms"
            )]
            let now = UnixMillis(input["now"].as_f64().unwrap() as i64);
            let alive_pids: Vec<u64> = input["alivePids"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(serde_json::Value::as_u64)
                .collect();
            let alive = |p: Pid| alive_pids.contains(&u64::from(p.0));
            let verdict = match classify_session(record.as_ref(), now, &alive) {
                Verdict::Keep => "keep",
                Verdict::End => "end",
                Verdict::Stale => "stale",
                Verdict::Delete => "delete",
            };
            assert_eq!(Some(verdict), row["expected"].as_str(), "{name}");
            seen += 1;
        }
        assert_eq!(seen, 10);
    }
}
