//! The idle-session reap: a live session whose last real event went quiet past its clock gets ONE
//! corrective done (`cc-watchdog.ts` `isClaudeIdleReapEligible`, `idleReapAgeEligible`, `correctIdleClaude`,
//! `correctIdleOnce`, `recordMovedSince`, `effectiveDoneAttempts`' persisted half; `:2543-2940`).

use std::borrow::Cow;
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::agents::antigravity::settle;
use crate::agents::codex::turn::turn_active_from_tail;
use crate::agents::cursor::UNKNOWN_OWNER_PID;
use crate::base::clock::UnixMillis;
use crate::base::fsx;
use crate::base::paths::process_env;
use crate::base::procs::{self, Pid};
use crate::session::SessionId;
use crate::session::record::{FieldValue, Record};

use super::Fix;
use super::hold_prune::decision_hold_is_live;
use crate::helper::codex_tui::locate_codex_owned_tui;
use crate::helper::envelope;
use crate::helper::post::{self, PostOutcome};
use crate::helper::run::Cycle;

/// The event-silence clock past which a hook-quiet session is considered idle (`CLAUDE_IDLE_REAP_MS`, 30
/// min): a resumed-but-never-prompted TUI, or a long-finished one whose Stop was dropped. Deliberately ≫
/// `HEARTBEAT_AFTER_MS` (5 min): the 5–30 min window is still heartbeated "working" (a legitimate long tool
/// run / subagent / permission wait), and only past 30 min does the reap take over.
pub const CLAUDE_IDLE_REAP_MS: f64 = 1_800_000.0;

/// The same clock for a CLAUDE session that was OPENED but never PROMPTED (`record.awaitingPrompt` — a
/// `SessionStart` with no hook after it; `CLAUDE_AWAITING_PROMPT_REAP_MS`). There the 30-min grace protects
/// nothing: it exists to cover a long hook-quiet tool run, and a session that has not taken a prompt has no
/// turn to be in the middle of. Live repro 2026-10-06: `claude --resume` left at the empty prompt sat
/// "Running" 12+ min (lastEvent "sessionStart", origin.source "resume", pid alive).
///
/// CROSS-REPO COUPLING — the value is bounded from ABOVE by the worker, not by taste. The worker
/// (api-status `server/src/cc.ts`, `DONE_ALERT_MIN_TURN_MS` = `60_000`) stamps turnStartedAtMs = envelope.ts
/// on the `SessionStart`'s op:start (or an update over a done row) and buzzes "Task finished" + expands the
/// island for any done whose envelope ts is ≥ 60 s past it. This reap's done is exactly such a done, so at
/// 60 s EVERY opened-and-left session buzzed. The latest a done can still be DELIVERED is the last bounded
/// retry: the first eligible sweep starts < threshold + `POLL_MS` after the open, and
/// `CLAUDE_IDLE_REAP_MAX_ATTEMPTS` POSTs go out on consecutive sweeps, so the 5th leaves at
/// 20 + 5 + 4×5 = 45 s (the unit test pins the looser threshold + `POLL_MS` + `MAX_ATTEMPTS` × `POLL_MS` =
/// 50 s < 60 s, so editing any of the three fails loudly). NOT covered by arithmetic: a sweep is `POLL_MS` of
/// sleep PLUS its own work, and a failing POST can hold it for its 2 s timeout — one such per sweep still
/// lands at ~55 s, but several sessions all timing out can push a last-retry delivery past 60 s and buzz
/// once. Retries only happen while the worker is failing, so that is the accepted residue.
///
/// From BELOW: a prompt passed on the command line fires `UserPromptSubmit` only after every plugin's
/// `SessionStart` hooks have returned — normally well under a second, but a slow one elsewhere can eat
/// seconds. 20 s still clears that in practice, and a wrong guess is cheap and SILENT (under the alert
/// threshold): one done frame, then the first real hook drops the marker and re-arms the row.
pub const CLAUDE_AWAITING_PROMPT_REAP_MS: f64 = 20_000.0;

/// Bound on the reap's corrective-done RETRIES (`CLAUDE_IDLE_REAP_MAX_ATTEMPTS`) — the SAME discipline as
/// the interrupt net. Past it the pairing is unreachable for this event, so the reap stops the every-5-s
/// re-POST loop and pins the record done LOCALLY — advancing it to the terminal state the RETIRE net keys
/// on, so a resumed-idle session whose reap can't reach the worker still frees its cap slot + retires
/// (record deleted, even OFFLINE) instead of re-POSTing a doomed done forever with the record frozen at
/// "sessionStart". 5 sweeps ≈ 25 s absorbs a transient blip without looping.
pub const CLAUDE_IDLE_REAP_MAX_ATTEMPTS: u32 = 5;

/// `isClaudeIdleReapEligible`: whether a KEPT (alive) session is an idle hook-only session past its reap
/// clock — the shared predicate the reap net and every heartbeat guard key on, so the two always agree (a
/// session the reaper wants to finish is never simultaneously heartbeated back to "working"). True iff
/// it's a Claude (also Cursor, Antigravity, Devin) session, not a provisional discovery row, its last REAL
/// event was a plain `working` update or a bare `sessionStart` (never `needsAttention`, which can
/// legitimately sit >30 min awaiting a permission answer, nor `done`), and `record.ts` is older than
/// [`CLAUDE_IDLE_REAP_MS`] — or [`CLAUDE_AWAITING_PROMPT_REAP_MS`] when the hook marked the session
/// `awaitingPrompt`. The short clock is chosen HERE, inside the one shared predicate and behind the
/// agent gate, so the reap, all three heartbeats and the transcript veto move to it together.
///
/// THE AGENT GATE IS AN ALLOW-LIST, never "not codex": this clock is a HEURISTIC, and every other agent
/// owns an authoritative end signal instead (codex: discovery / idle-provisional + the notify backstop;
/// opencode: the plugin's `session.idle` event). Guessing "done" over one of those is a lie, not a
/// backstop — a quiet-but-live session would be marked finished.
pub fn is_idle_reap_eligible(record: &Record, now: UnixMillis) -> bool {
    is_idle_reap_eligible_with(record, now, &transcript_mtime_ms)
}

/// [`is_idle_reap_eligible`] with the transcript-mtime reader injected (epoch ms, `None` on any error).
pub fn is_idle_reap_eligible_with(
    record: &Record,
    now: UnixMillis,
    transcript_mtime: &dyn Fn(&str) -> Option<f64>,
) -> bool {
    // Cursor joins Claude here, and ONLY here: like Claude its hooks are its sole signal (no discovery, no
    // notify, no resident plugin), so a dropped `stop` — or a row whose owner pid could not be found
    // (CURSOR_UNKNOWN_OWNER_PID) — has nothing else to finish it. It never sets `awaitingPrompt`, so it
    // only ever gets the 30-min clock. Antigravity joins for the same reason, and because its turns can end
    // with NO event (PostInvocation/Stop are skipped on a user interrupt): this clock, with the
    // transcript-mtime veto below, is what settles such a row. Devin joins too: its hooks are its only
    // signal, and a `devin -p` run that rejects a tool ends with SessionEnd and NO Stop. Muse joins too: its
    // hooks are its only signal.
    if !matches!(
        envelope::record_agent(record),
        "claude" | "cursor" | "antigravity" | "devin" | "muse"
    ) {
        return false;
    }
    if record.provisional() {
        return false;
    }
    let idle_ms = if record.awaiting_prompt() {
        CLAUDE_AWAITING_PROMPT_REAP_MS
    } else {
        CLAUDE_IDLE_REAP_MS
    };
    // A question ends only with an answer, or with its process. A Muse whose process nobody found (pid 1, usual on
    // Windows) is never seen to end: its question gets the same clock. A card that is still open holds the reap off.
    let asks = record.last_event() == Some("needsAttention")
        && record.agent_literal() == Some("muse")
        && record.pid() == Some(UNKNOWN_OWNER_PID);
    (asks || is_working(record)) && silent_for(record, now, transcript_mtime, idle_ms)
}

fn is_working(record: &Record) -> bool {
    matches!(record.last_event(), Some("working" | "sessionStart"))
}

/// `idleReapAgeEligible`: the clock/transcript half every agent's reap shares. `idle_ms` is the silence
/// both clocks are held to; only the Claude gate above ever shortens it.
fn age_eligible(
    record: &Record,
    now: UnixMillis,
    transcript_mtime: &dyn Fn(&str) -> Option<f64>,
    idle_ms: f64,
) -> bool {
    is_working(record) && silent_for(record, now, transcript_mtime, idle_ms)
}

/// No event for `idle_ms`, and nothing written to the transcript either.
fn silent_for(
    record: &Record,
    now: UnixMillis,
    transcript_mtime: &dyn Fn(&str) -> Option<f64>,
    idle_ms: f64,
) -> bool {
    let now = ms(now);
    let Some(ts) = record.number_field("ts") else {
        return false;
    };
    if now - ts < idle_ms {
        return false;
    }
    // Transcript-liveness veto: record.ts only advances on real hooks, but CC streams the turn into the
    // session JSONL continuously — a transcript written within the reap window means the turn is alive
    // (long tool run / subagent fan-out), so reaping it "done" would be a lie. Any stat failure falls back
    // to the pre-guard behavior (eligible): the guard can only reduce false reaps, never add them.
    if let Some(path) = record.transcript().filter(|t| !t.is_empty())
        && let Some(m) = transcript_mtime(path).filter(|m| m.is_finite())
        && now - m < idle_ms
    {
        return false;
    }
    true
}

/// The default transcript-mtime reader: `statSync(path).mtimeMs` (follows links), `None` on any error.
fn transcript_mtime_ms(path: &str) -> Option<f64> {
    mtime_ms(Path::new(path)).ok()
}

fn mtime_ms(path: &Path) -> io::Result<f64> {
    let since = std::fs::metadata(path)?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(since.as_secs_f64() * 1000.0)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far inside f64's exact integer range"
)]
const fn ms(now: UnixMillis) -> f64 {
    now.0 as f64
}

/// `Math.floor(ms / 1000)`: a blob's `at` (epoch SECONDS) from an epoch-ms clock.
pub(super) fn floor_seconds(ms_value: f64) -> f64 {
    (ms_value / 1000.0).floor()
}

/// `Math.floor(now / 1000)` for "now".
pub(super) fn now_seconds(now: UnixMillis) -> f64 {
    floor_seconds(ms(now))
}

pub(super) use super::snapshot::{record_unmoved_at as unmoved, write_record_at as write_at};

/// `correctIdleClaude`: the idle reap for one still-alive session (see [`correct_once`]). The sweep and
/// the Antigravity settle tick can reach the same session: one reap at a time, so a done is never `POSTed`
/// twice.
pub async fn correct_idle(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
) -> Fix {
    if !cx.state.idle_reap_in_flight.insert(id.clone()) {
        return Fix::Uncorrected;
    }
    let fix = correct_once(cx, path, id, record, now).await;
    cx.state.idle_reap_in_flight.remove(id);
    fix
}

/// Is this record reap-DECIDED? Claude-family agents keep the historical event/transcript clock; Codex
/// additionally requires a correlated live TUI and a readable exact rollout proving the turn is idle (the
/// record comes back with that TUI pid stamped); Antigravity may settle sooner on its own IDLE status.
fn reap_decided<'r>(
    cx: &mut Cycle<'_>,
    id: &SessionId,
    record: &'r Record,
    now: UnixMillis,
) -> Option<Cow<'r, Record>> {
    match envelope::record_agent(record) {
        "codex" => {
            // Sound Codex equivalent: clock silence alone is insufficient because record.pid may be the
            // immortal app-server and a legitimate long turn can be hook-quiet. Require all three pieces:
            // age + stale rollout mtime, an exact rollout path, and a conservatively correlated LIVE TUI
            // whose exact rollout says no turn is active. Any missing/failing evidence fails open to
            // tracking.
            if record.provisional()
                || !age_eligible(record, now, &transcript_mtime_ms, CLAUDE_IDLE_REAP_MS)
            {
                return None;
            }
            let transcript = record.transcript().filter(|t| !t.is_empty())?;
            let tui = match record.number_field("tuiPid") {
                Some(pid) => Pid::from_f64(pid),
                None => locate_codex_owned_tui(cx.env, id, record),
            }
            .filter(|pid| procs::alive(*pid))?;
            // Stricter than discovery's deliberately idle-biased probe: retirement may not translate an
            // unreadable rollout into "idle". Read the exact hook-owned path; any IO/stat failure fails
            // open.
            let rollout = Path::new(transcript);
            let tail = fsx::read_suffix(rollout, 8 * 1024).ok()?;
            let silent_for = ms(cx.env.now()) - mtime_ms(rollout).ok()?;
            if turn_active_from_tail(&tail, silent_for) {
                return None;
            }
            let mut stamped = record.clone();
            stamped.set_value("tuiPid", tui.0.into());
            Some(Cow::Owned(stamped))
        }
        "antigravity" => {
            // The 30-min clock stays the last resort; Antigravity's own IDLE run status settles it sooner.
            if !is_idle_reap_eligible(record, now) && !settle::owner_gone(record, procs::alive) {
                let probe_now = cx.env.now();
                let runs = &mut cx.state.agy_runs;
                let settled = settle::run_settled(record, now, || {
                    runs.run_status(id, record.transcript(), probe_now, &process_env)
                });
                if !settled || settle::turn_continuing(&cx.env.paths.sessions_dir(), id, now) {
                    return None;
                }
            }
            Some(Cow::Borrowed(record))
        }
        _ => is_idle_reap_eligible(record, now).then_some(Cow::Borrowed(record)),
    }
}

/// `correctIdleOnce`. Once gated — exactly like the interrupt net — the session is DECIDED done and the
/// only remaining question is delivery. It POSTs a corrective op:done (the SAME envelope the interrupt net
/// posts, with `at` FROZEN at record.ts so an hours-idle resumed session ages out rather than looking
/// freshly finished) and settles the record so the reap can neither re-fire forever nor let the heartbeat
/// re-raise "working":
///  - delivered → pin lastEvent:"done" + sentDone + op:"done" (and CLEAR doneAttempts) so the gate closes,
///    the heartbeat gates off, and the next hook re-arms from a done.
///  - failed    → BOUNDED retry: bump record.doneAttempts and keep the record for next sweep (doneAttempts>0
///    also holds the heartbeat off). Past [`CLAUDE_IDLE_REAP_MAX_ATTEMPTS`] it stops `POSTing` and pins the
///    record done LOCALLY — advancing it to the terminal state RETIRE keys on, so the slot frees + the row
///    retires even OFFLINE. The worker's own eviction resolves the phone.
///
/// Returns `Corrected` (a done landed), `Pending` (reap-decided, not delivered: retrying or capped),
/// `Uncorrected` (not eligible, or the record moved under it) or `Revoked`.
async fn correct_once(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    snapshot: &Record,
    now: UnixMillis,
) -> Fix {
    // THE STALE-SNAPSHOT GUARD (every agent). `snapshot` is what the sweep read at its top, and every step
    // below sits behind awaits — the hold gate, Codex's proofs, a POST of up to 2 s. With the
    // awaiting-prompt reap firing seconds after a session opens, the user's FIRST prompt lands in exactly
    // that window, and a blind `{...record, done}` would stamp a turn that just started as finished (and
    // gate every self-heal net off on it). So: re-read before the POST and before each write, and stand
    // down if the record moved. Stricter than the done-debt net's null fallback on purpose: that net is
    // repaying a done a real Stop produced; this one is acting on a guess.
    let agent = envelope::record_agent(snapshot);
    let Some(record) = reap_decided(cx, id, snapshot, now) else {
        return Fix::Uncorrected;
    };
    // THE LIVE-HOLD GATE — the same rule the interrupt net applies: a session with an open Allow/Deny card
    // is not idle, whatever its clocks say. Reachable when the record still reads a long-silent
    // `working`/`sessionStart` mid-hold, i.e. CC's permission `Notification` (which would have written
    // needsAttention, a state this reap already excludes) was dropped. Deferral, never a write: the reap
    // re-derives the same verdict on any later sweep once the hold is gone.
    if decision_hold_is_live(&cx.env.paths.sessions_dir(), id, now) {
        return Fix::Uncorrected;
    }
    // Bounded against disk AND memory — a persistently-failing record write must not reset the reap's
    // retry budget to zero on every sweep.
    let attempts = cx.state.effective_done_attempts(id, &record);
    // Retry exhausted: stop the every-sweep re-POST and pin done LOCALLY so the record reaches the terminal
    // state RETIRE keys on. "pending": reap handled, not delivered.
    if attempts >= CLAUDE_IDLE_REAP_MAX_ATTEMPTS {
        if !unmoved(path, snapshot) {
            return Fix::Uncorrected;
        }
        // A pin that didn't land keeps the in-memory count, or the cap would restart the retry cycle forever.
        if write_at(path, &pinned_done(&record, None)).is_ok() {
            cx.state.clear_done_attempts(id);
        }
        return Fix::Pending;
    }
    // A hook landed since the sweep read it → not ours to finish.
    if !unmoved(path, snapshot) {
        return Fix::Uncorrected;
    }
    // The done blob's `at` is FROZEN at the record's last REAL event (record.ts, epoch seconds) — NOT now:
    // this session has been idle for a long time, so stamping "now" would make the phone show a
    // freshly-finished row that never ages out — the very "eternally fresh" bug this reap exists to kill.
    // (The envelope `ts` stays now so the worker accepts the frame.)
    let at = record.number_field("ts").map(floor_seconds);
    let Some(done) = envelope::done(
        id,
        &record,
        agent,
        cx.env.now(),
        &cx.config.e2e_key,
        at,
        None,
        cx.state.codex_bridge_down,
    ) else {
        return Fix::Uncorrected;
    };
    // An Antigravity row keeps the done blob: the reply receipts re-send the record's blob, and the old one
    // still says working.
    let blob = if agent == "antigravity" {
        done.get("blob").and_then(Value::as_str).map(str::to_owned)
    } else {
        None
    };
    // Through the shared done poster: a relay with no row for the session gets it introduced first (D78).
    let (outcome, _) = post::post_done(cx, id, &record, done, post::POST_TIMEOUT).await;
    if outcome == PostOutcome::Revoked {
        return Fix::Revoked;
    }
    // A hook landed DURING the POST: write nothing over it. If the done was delivered the worker may
    // briefly show it, and the session's very next hook re-raises working — the hook's record is the truth.
    if !unmoved(path, snapshot) {
        cx.state.clear_done_attempts(id);
        return Fix::Uncorrected;
    }
    if outcome == PostOutcome::Delivered {
        // Rewrite failed — worst case the net re-POSTs a done next sweep, which the worker drops.
        let _ = write_at(path, &pinned_done(&record, blob.as_deref()));
        cx.state.clear_done_attempts(id);
        return Fix::Corrected;
    }
    // Transient failure: the incremented counter bounds the retry and — because doneAttempts > 0 — holds
    // the heartbeat off. Memory first: the bound holds even if the write below fails.
    let next = attempts.saturating_add(1);
    cx.state.note_done_attempt(id, &record, next);
    let mut counted = record.into_owned();
    counted.patch(&[("doneAttempts", FieldValue::Int(i64::from(next)))]);
    let _ = write_at(path, &counted);
    Fix::Pending
}

/// `{...record, [blob], lastEvent:"done", sentDone:true, op:"done", doneAttempts:undefined,
/// awaitingPrompt:undefined}`. `awaitingPrompt` is spent with the reap it triggered: a done row must not
/// keep claiming a prompt is owed (a later `SessionStart` sets it afresh).
fn pinned_done(record: &Record, blob: Option<&str>) -> Record {
    let mut pinned = record.clone();
    if let Some(blob) = blob {
        pinned.patch(&[("blob", FieldValue::Text(blob))]);
    }
    pinned.patch(&[
        ("lastEvent", FieldValue::Text("done")),
        ("sentDone", FieldValue::Bool(true)),
        ("op", FieldValue::Text("done")),
        ("doneAttempts", FieldValue::Absent),
        ("awaitingPrompt", FieldValue::Absent),
    ]);
    pinned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};
    use crate::helper::nets::snapshot::{persisted_done_attempts, record_moved_since};
    #[cfg(unix)]
    use crate::helper::run::HelperState;
    #[cfg(unix)]
    use crate::helper::run::test_rig::Rig;
    #[cfg(unix)]
    use crate::helper::run::test_rig::counting_relay;

    fn rec(json: &str) -> Record {
        Record::parse(json).unwrap()
    }

    #[test]
    fn idle_reap_eligibility_vectors() {
        let mut seen = 0;
        for row in rows("ledger-watchdog-gates.json") {
            let name = str_at(&row, "/name");
            if !name.starts_with("isClaudeIdleReapEligible") {
                continue;
            }
            let input = &row["input"];
            let record = rec(&input["record"].to_string());
            #[expect(
                clippy::cast_possible_truncation,
                reason = "vector clocks are integral epoch ms"
            )]
            let now = UnixMillis(input["now"].as_f64().unwrap() as i64);
            let mtime = input
                .get("transcriptMtimeMs")
                .and_then(serde_json::Value::as_f64);
            let got = is_idle_reap_eligible_with(&record, now, &|_| mtime);
            assert_eq!(Some(got), row["expected"].as_bool(), "{name}");
            seen += 1;
        }
        assert!(seen >= 16);
    }

    #[test]
    fn the_awaiting_prompt_reap_lands_under_the_workers_alert_floor() {
        // threshold + POLL_MS + MAX_ATTEMPTS × POLL_MS < DONE_ALERT_MIN_TURN_MS (api-status cc.ts).
        let poll_ms = 5_000.0;
        let worst = CLAUDE_AWAITING_PROMPT_REAP_MS
            + poll_ms
            + f64::from(CLAUDE_IDLE_REAP_MAX_ATTEMPTS) * poll_ms;
        assert!(worst < 60_000.0, "{worst}");
    }

    #[test]
    fn an_empty_or_non_string_agent_is_claude() {
        let now = UnixMillis(100_000_000);
        for agent in [r#""agent":"","#, r#""agent":5,"#, ""] {
            let r = rec(&format!(
                r#"{{{agent}"ts":98200000,"lastEvent":"working"}}"#
            ));
            assert!(is_idle_reap_eligible_with(&r, now, &|_| None), "{agent}");
        }
        let fresh = rec(r#"{"ts":98200000,"lastEvent":"working","transcript":"/t"}"#);
        assert!(!is_idle_reap_eligible_with(&fresh, now, &|_| Some(
            99_000_000.0
        )));
        assert!(is_idle_reap_eligible_with(&fresh, now, &|_| Some(f64::NAN)));
    }

    /// A question of a Muse nobody can see end goes after the same 30 minutes; any other question waits.
    #[test]
    fn only_a_muse_without_an_owner_has_its_question_ended() {
        let now = UnixMillis(100_000_000);
        for (agent, pid, ts, ends) in [
            ("muse", 1, 98_200_000, true),
            ("muse", 1, 98_200_001, false),
            ("muse", 77, 98_200_000, false),
            ("cursor", 1, 98_200_000, false),
            ("claude", 1, 98_200_000, false),
        ] {
            let r = rec(&format!(
                r#"{{"agent":"{agent}","pid":{pid},"ts":{ts},"lastEvent":"needsAttention"}}"#
            ));
            let got = is_idle_reap_eligible_with(&r, now, &|_| None);
            assert_eq!(got, ends, "{agent} {pid} {ts}");
        }
    }

    #[test]
    fn moved_is_judged_like_strict_inequality() {
        let a = rec(r#"{"ts":5,"lastEvent":"working","op":"update","title":"x"}"#);
        assert!(!record_moved_since(
            &a,
            &rec(r#"{"ts":5.0,"lastEvent":"working","op":"update","title":"y"}"#)
        ));
        assert!(record_moved_since(
            &a,
            &rec(r#"{"ts":6,"lastEvent":"working","op":"update"}"#)
        ));
        assert!(record_moved_since(
            &a,
            &rec(r#"{"ts":5,"lastEvent":"working"}"#)
        ));
        let obj = rec(r#"{"ts":{},"lastEvent":"working","op":"update"}"#);
        assert!(record_moved_since(&obj, &obj), "two objects are never ===");
        assert_eq!(persisted_done_attempts(&rec(r#"{"doneAttempts":3}"#)), 3);
        assert_eq!(persisted_done_attempts(&rec(r#"{"doneAttempts":-2}"#)), 0);
        assert_eq!(persisted_done_attempts(&rec(r#"{"doneAttempts":"3"}"#)), 0);
    }

    /// An idle Claude row past its 30-min clock, as the sweep would snapshot it, with `extra` keys merged.
    #[cfg(unix)]
    fn idle_row(rig: &Rig, id: &str, extra: &Value) -> (std::path::PathBuf, SessionId, Record) {
        #[expect(
            clippy::cast_precision_loss,
            reason = "epoch milliseconds are far inside f64's exact integer range"
        )]
        let ts = (rig.env.now().0 as f64 - CLAUDE_IDLE_REAP_MS - 60_000.0).floor();
        let mut json = serde_json::json!({
            "pid": std::process::id(), "ts": ts, "lastEvent": "working", "op": "update",
        });
        for (k, v) in extra.as_object().unwrap() {
            json[k] = v.clone();
        }
        rig.record(id, &json);
        (
            rig.sessions().join(format!("{id}.json")),
            SessionId::parse(id).unwrap(),
            rec(&json.to_string()),
        )
    }

    /// WDA-95: `CLAUDE_IDLE_REAP_MAX_ATTEMPTS = 5` bounds the reap's retries. Below the cap a failing POST
    /// goes out and the persisted count is bumped; AT the cap no POST goes out and the record is pinned done
    /// LOCALLY (lastEvent/op done, sentDone, the count cleared) so RETIRE can fire offline.
    #[cfg(unix)] // Windows: uses the helper test rig, Unix only (helper/run.rs)
    #[test]
    fn the_idle_reap_retry_is_bounded_at_five_attempts() {
        use std::sync::atomic::Ordering;
        assert_eq!(CLAUDE_IDLE_REAP_MAX_ATTEMPTS, 5);
        let (url, posts) = counting_relay();
        let rig = Rig::with_url("idle-reap-cap", &url);
        let mut state = HelperState::new();

        let (path, id, below) = idle_row(&rig, "below", &serde_json::json!({"doneAttempts": 4}));
        let now = rig.env.now();
        let fix = rig.cycle(&mut state, async |cx| {
            correct_idle(cx, &path, &id, &below, now).await
        });
        assert_eq!(fix, Fix::Pending);
        assert_eq!(posts.load(Ordering::SeqCst), 1, "below the cap: one POST");
        let after = rig.read_record("below");
        assert_eq!(after["doneAttempts"], 5);
        assert_eq!(after["lastEvent"], "working", "a failed POST pins nothing");

        let before = posts.load(Ordering::SeqCst);
        let (path, id, capped) = idle_row(
            &rig,
            "capped",
            &serde_json::json!({"doneAttempts": 5, "awaitingPrompt": true}),
        );
        let now = rig.env.now();
        let fix = rig.cycle(&mut state, async |cx| {
            correct_idle(cx, &path, &id, &capped, now).await
        });
        assert_eq!(fix, Fix::Pending);
        assert_eq!(posts.load(Ordering::SeqCst), before, "at the cap: no POST");
        let pinned = rig.read_record("capped");
        assert_eq!(pinned["lastEvent"], "done");
        assert_eq!(pinned["op"], "done");
        assert_eq!(pinned["sentDone"], true);
        assert!(pinned.get("doneAttempts").is_none());
        assert!(pinned.get("awaitingPrompt").is_none());
    }

    /// WDB-05: one reap per session at a time. A session already in flight (the sweep and the Antigravity
    /// settle tick reaching it together) is `Uncorrected` with no POST and no write; a normal call takes
    /// the session out of the in-flight set when it returns.
    #[cfg(unix)] // Windows: uses the helper test rig, Unix only (helper/run.rs)
    #[test]
    fn a_session_already_being_reaped_is_left_alone() {
        use std::sync::atomic::Ordering;
        let (url, posts) = counting_relay();
        let rig = Rig::with_url("idle-reap-in-flight", &url);
        let mut state = HelperState::new();
        let (path, id, row) = idle_row(&rig, "s1", &serde_json::json!({}));
        let now = rig.env.now();

        state.idle_reap_in_flight.insert(id.clone());
        let fix = rig.cycle(&mut state, async |cx| {
            correct_idle(cx, &path, &id, &row, now).await
        });
        assert_eq!(fix, Fix::Uncorrected);
        assert_eq!(posts.load(Ordering::SeqCst), 0, "no second done POST");
        assert!(
            rig.read_record("s1").get("doneAttempts").is_none(),
            "no write"
        );
        assert!(
            state.idle_reap_in_flight.contains(&id),
            "the other reap still owns it"
        );

        state.idle_reap_in_flight.clear();
        let fix = rig.cycle(&mut state, async |cx| {
            correct_idle(cx, &path, &id, &row, now).await
        });
        assert_eq!(fix, Fix::Pending, "the reap ran: a failed POST is a retry");
        assert_eq!(posts.load(Ordering::SeqCst), 1);
        assert!(
            !state.idle_reap_in_flight.contains(&id),
            "removed after a normal call"
        );
    }
}
