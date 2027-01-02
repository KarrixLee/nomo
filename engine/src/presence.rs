//! The presence ping: "who is coding, is anyone waiting" (`core/presence.ts`, started and stopped by
//! `cc-watchdog.ts` `run()`; AD-120..125).
//!
//! Sent for EVERY pairing, Pro or free, from the helper while it runs: at once when the state changes (an
//! agent starts or stops coding, a prompt starts or stops waiting), else every 60 s as a heartbeat. The
//! body is `{coding, waiting}` — the agent ids that have a turn open and one yes/no for "an agent is
//! waiting for approval" — plus, since 2.5.3, one `agent` + `pluginVersion` pair (dropped against a server
//! that 400s them). No session ids, titles, folders, commands or timing beyond the request itself. The
//! reply carries the pairing's tier, which is how the plugin learns a free → Pro flip or Pro → free.
//!
//! Since 2.5.5 (NOM-290) every ping also carries one header, `x-cc-codex-hooks: trusted | needs-retrust |
//! untrusted | unknown`: whether Codex runs Nomo's hooks or holds them for a re-trust
//! (`agents/codex/trust.rs`). A header, not a body key: a worker that predates it ignores it (an extra body
//! key is a 400), and the clear-on-stop ping sends none (it says nothing about Codex, so the worker keeps
//! what it holds). The verdict is part of the loop's change key, so a flip goes out on the next check past
//! the 27 s gap, both ways.
//!
//! How the run loop drives it:
//! - start: [`Presence::start`] once, after the courier (inside the helper's Tokio runtime; it spawns the
//!   loop task). Skip it entirely when `NOMO_NO_SERVICES` names `presence`.
//! - every cycle: [`Presence::take_gone`] — the pairing a 404/410 answer was for, taken (one gone strike
//!   for that pairing). Presence itself resets the shared gone streak on any tier answer (`onResult`).
//! - at the `finally`: [`Presence::stop`] with the "clear?" predicate (`idleExit && !successorHolds…`),
//!   asked only right before the last empty POST.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::agents::codex::trust::{CodexHooks, TrustWatch};
use crate::base::clock::{Clock, UnixMillis};
use crate::base::config::{Config, PairingId, load_config};
use crate::base::json::{LenientStr, from_object_text, to_js_json};
use crate::base::parsed_files::ParsedFiles;
use crate::base::paths::StatePaths;
use crate::base::seams::{Seams, scaled};
use crate::base::tier::{clear_free_mode, is_not_pro_response, mark_free_mode, reset_gone_strikes};
use crate::base::version::{PluginVersion, version_outranks};
use crate::wire::relay::{Auth, RelayClient, presence_request};

/// Heartbeat while nothing changes (the server forgets a presence 180 s after the last one).
pub const PRESENCE_EVERY_MS: f64 = 60_000.0;
/// How often the loop re-reads the local session records. Local only: no request unless the state
/// changed or the heartbeat is due.
pub const PRESENCE_CHECK_MS: f64 = 5_000.0;
/// Minimum gap between two presence POSTs, change or not, counted from the previous one's ANSWER. The
/// server refuses (429) a POST within 25 s of the last one it stored, and it stores before it answers, so
/// the gap it sees is never shorter than this, however slow the previous request was; +2 s is margin.
/// Also what keeps state flapping from turning into a POST burst (workers.dev bans those silently).
pub const PRESENCE_MIN_GAP_MS: f64 = 27_000.0;
/// A worker that predates per-agent versions 400s a body carrying them; leave them off this long.
pub const PRESENCE_VERSION_REPROBE_MS: f64 = 6.0 * 60.0 * 60_000.0;
/// The server accepts at most 8 distinct agent ids.
const MAX_CODING: usize = 8;
/// What the server holds when nobody is coding: the stop's "already clear" test.
const EMPTY_KEY: &str = r#"{"coding":[],"waiting":false}"#;
/// A session record is at most two 262,144-code-point texts plus small fields (`session/record.rs`).
const RECORD_READ_LIMIT: usize = 4 * 1024 * 1024 + 64 * 1024;
/// Gone answers waiting for the run loop. One per POST and POSTs are ≥ 27 s apart, so the loop (every
/// 5 s) never lets more than one pile up; a full queue drops the extra (same pairing, same strike).
const GONE_QUEUE: usize = 4;

/// The loop's three intervals, all scaled by `NOMO_TIME_SCALE` (`test-seams.ts`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresenceTimes {
    pub every_ms: f64,
    pub check_ms: f64,
    pub min_gap_ms: f64,
}

impl PresenceTimes {
    pub fn scaled_by(time_scale: f64) -> Self {
        PresenceTimes {
            every_ms: scaled(PRESENCE_EVERY_MS, time_scale),
            check_ms: scaled(PRESENCE_CHECK_MS, time_scale),
            min_gap_ms: scaled(PRESENCE_MIN_GAP_MS, time_scale),
        }
    }
}

/// What presence reads from one session record: only these four keys are parsed (the rest of a record,
/// up to megabytes of plan text, is skipped without being kept).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceRecord {
    /// `agentKindOf(record.agent)`: the literal, or `claude` for a missing/empty/non-string one.
    pub agent: String,
    /// A turn is open: `lastEvent` is `working` or `needsAttention`, and `op` is neither `done` nor `end`.
    pub coding: bool,
    /// …and it is the `needsAttention` kind.
    pub waiting: bool,
    /// The record's own integration version (non-empty string only).
    pub plugin_version: Option<String>,
}

#[derive(Deserialize)]
struct RecordFields<'a> {
    #[serde(borrow, default)]
    op: LenientStr<'a>,
    #[serde(rename = "lastEvent", borrow, default)]
    last_event: LenientStr<'a>,
    #[serde(borrow, default)]
    agent: LenientStr<'a>,
    #[serde(rename = "pluginVersion", borrow, default)]
    plugin_version: LenientStr<'a>,
}

/// One record's presence facts, or `None` for text that is not a JSON object (a half-written file).
pub fn parse_presence_record(text: &str) -> Option<PresenceRecord> {
    let mut scratch = None;
    let f: RecordFields<'_> = from_object_text(text, &mut scratch)?;
    let ended = matches!(f.op.get(), Some("done" | "end"));
    let event = f.last_event.get();
    Some(PresenceRecord {
        agent: f.agent.non_empty().unwrap_or("claude").to_owned(),
        coding: !ended && matches!(event, Some("working" | "needsAttention")),
        waiting: !ended && event == Some("needsAttention"),
        plugin_version: f.plugin_version.non_empty().map(str::to_owned),
    })
}

/// Every `sessions/*.json` record's presence facts; an unreadable or unparseable file is skipped. A file
/// unchanged since the last check is not read again ([`ParsedFiles`], pruned here to this listing; NOM-246).
/// Blocking file I/O: called through `spawn_blocking`.
pub fn read_presence_records(
    sessions_dir: &Path,
    files: &mut ParsedFiles<PresenceRecord>,
) -> Vec<PresenceRecord> {
    let Ok(entries) = std::fs::read_dir(sessions_dir) else {
        files.retain_listed(&[]);
        return Vec::new();
    };
    let names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        // Exactly `.json`, case and all (`name.endsWith(".json")`).
        .filter(|name| name.strip_suffix(".json").is_some())
        .collect();
    let records = names
        .iter()
        .filter_map(|name| files.read(sessions_dir, name, RECORD_READ_LIMIT, parse_presence_record))
        .collect();
    files.retain_listed(&names);
    records
}

/// The rows of an agent the app cannot draw yet: somebody codes with it all the same. They never say that an
/// agent waits for the person, which the phone could show nothing about.
fn read_waiting_records(
    dir: &Path,
    files: &mut ParsedFiles<PresenceRecord>,
) -> Vec<PresenceRecord> {
    let mut records = read_presence_records(dir, files);
    for record in &mut records {
        record.waiting = false;
    }
    records
}

/// The presence state (`Presence`), serialised as the POST body's first two keys and as the loop's key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PresenceState {
    pub coding: Vec<String>,
    pub waiting: bool,
}

impl PresenceState {
    /// `JSON.stringify({coding, waiting})`: the loop's change key.
    fn key(&self) -> Option<String> {
        to_js_json(self).ok()
    }
}

/// The loop's change key: the state's key, then the Codex verdict on its own line (the JSON key holds no
/// raw newline), so a verdict flip alone is a change.
fn change_key(state_key: &str, codex: CodexHooks) -> String {
    format!("{state_key}\ncodexHooks={}", codex.as_str())
}

/// The state part of a change key (what the server holds as presence).
fn state_part(key: &str) -> &str {
    key.split('\n').next().unwrap_or(key)
}

/// `buildPresence`: an agent is "coding" while one of its sessions has a turn open (working, or blocked
/// on the user); a session idle at its prompt (done) or just opened is not. First-seen order, deduped,
/// at most 8.
pub fn build_presence(records: &[PresenceRecord]) -> PresenceState {
    let mut coding: Vec<String> = Vec::new();
    let mut waiting = false;
    for r in records.iter().filter(|r| r.coding) {
        if !coding.contains(&r.agent) {
            // The body owns its list; the records are dropped after this check.
            coding.push(r.agent.clone());
        }
        waiting |= r.waiting;
    }
    coding.truncate(MAX_CODING);
    PresenceState { coding, waiting }
}

/// One agent's integration version for this POST (`PresenceVersion`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresenceVersion<'a> {
    pub agent: &'a str,
    pub plugin_version: &'a str,
}

/// `presenceVersion`: which agent's version this POST reports. The server takes ONE pair per POST and
/// keeps each agent's for 7 days, so the helper takes the agents in turn, one per heartbeat minute
/// (`floor(now / every) % n` over the agents sorted as JavaScript sorts strings). The version is the one
/// each session's OWN integration stamped (the highest when two disagree), never the helper's. `None`
/// when no record names one.
pub fn presence_version(
    records: &[PresenceRecord],
    now: f64,
    every_ms: f64,
) -> Option<PresenceVersion<'_>> {
    let mut best: Vec<PresenceVersion<'_>> = Vec::new();
    for r in records {
        let Some(v) = r.plugin_version.as_deref() else {
            continue;
        };
        match best.iter_mut().find(|b| b.agent == r.agent) {
            Some(held) if version_outranks(v, Some(held.plugin_version)) => held.plugin_version = v,
            Some(_) => {}
            None => best.push(PresenceVersion {
                agent: &r.agent,
                plugin_version: v,
            }),
        }
    }
    if best.is_empty() {
        return None;
    }
    // `Array#sort` compares UTF-16 code units.
    best.sort_by(|a, b| a.agent.encode_utf16().cmp(b.agent.encode_utf16()));
    let minute = (now / every_ms).floor();
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a handful of agents; `rem_euclid` keeps the index in 0..len"
    )]
    let index = minute.rem_euclid(best.len() as f64) as usize;
    best.get(index).copied()
}

/// `presenceDue`: a changed state goes out on the first check at least `min_gap` after the last attempt
/// ended; an unchanged one that the server accepted is refreshed `every` after that. `sent_key` is the
/// last state the server ACCEPTED (`None` after a gone/unknown answer, so it retries); no attempt yet is
/// always due.
pub fn presence_due(
    key: &str,
    sent_key: Option<&str>,
    last_attempt_at: Option<f64>,
    now: f64,
    times: &PresenceTimes,
) -> bool {
    let gap = if sent_key == Some(key) {
        times.every_ms
    } else {
        times.min_gap_ms
    };
    last_attempt_at.is_none_or(|at| now - at >= gap)
}

/// What one presence POST said (`PresenceResult`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresenceAnswer {
    Pro,
    Free,
    /// The pairing no longer exists (410, or 404 with the server's own `{"error":"not found"}`).
    Gone,
    /// Nothing (409, 429, 5xx, an older server's bare route 404, offline): the marker is left alone.
    Silent,
}

#[derive(Deserialize)]
struct ReplyFields<'a> {
    #[serde(borrow, default)]
    tier: LenientStr<'a>,
    #[serde(borrow, default)]
    error: LenientStr<'a>,
}

/// Classify one reply: 2xx → its JSON `tier`; the shared "not Pro" 403 → free; gone; else silent.
pub fn presence_answer(status: u16, body: &str) -> PresenceAnswer {
    let mut scratch = None;
    let fields = from_object_text::<ReplyFields<'_>>(body, &mut scratch);
    let tier = fields.as_ref().and_then(|f| f.tier.get());
    let error = fields.as_ref().and_then(|f| f.error.get());
    if (200..300).contains(&status) {
        match tier {
            Some("free") => PresenceAnswer::Free,
            Some("pro") => PresenceAnswer::Pro,
            _ => PresenceAnswer::Silent,
        }
    } else if is_not_pro_response(status, body) {
        PresenceAnswer::Free
    } else if status == 410 || (status == 404 && error == Some("not found")) {
        PresenceAnswer::Gone
    } else {
        PresenceAnswer::Silent
    }
}

/// The remembered "this worker 400s version keys" (in memory, per helper process).
#[derive(Debug, Clone, Copy, Default)]
pub struct VersionProbe {
    refused_until: f64,
}

#[derive(Serialize)]
struct Body<'a> {
    coding: &'a [String],
    waiting: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<&'a str>,
    #[serde(rename = "pluginVersion", skip_serializing_if = "Option::is_none")]
    plugin_version: Option<&'a str>,
}

/// `sendPresence`: POST one ping and apply the tier it reports to the free-mode marker. A 400 while the
/// version keys were sent → remember the refusal for 6 h and resend at once without them (a 400 stored
/// nothing, so the 25 s gate does not apply). `codex` is the `x-cc-codex-hooks` header (`None`: no header).
/// Never fails: every error is [`PresenceAnswer::Silent`].
#[expect(
    clippy::too_many_arguments,
    reason = "one ping's inputs, each a different owner's; a struct would only rename them"
)]
pub async fn send_presence(
    client: &RelayClient,
    config: &Config,
    paths: &StatePaths,
    state: &PresenceState,
    version: Option<PresenceVersion<'_>>,
    codex: Option<CodexHooks>,
    probe: &mut VersionProbe,
    clock: Clock,
) -> PresenceAnswer {
    let auth = Auth {
        pairing_id: &config.pairing_id,
        pc_secret: &config.pc_secret,
    };
    let helper_version = PluginVersion::current();
    let post = |with_version: bool| {
        let v = version.filter(|_| with_version);
        let request = to_js_json(&Body {
            coding: &state.coding,
            waiting: state.waiting,
            agent: v.map(|v| v.agent),
            plugin_version: v.map(|v| v.plugin_version),
        })
        .map(|body| {
            presence_request(
                &config.url,
                auth,
                &helper_version,
                body,
                codex.map(CodexHooks::as_str),
            )
        });
        async move {
            match request {
                Ok(r) => client.send(&r).await.ok(),
                Err(_) => None,
            }
        }
    };
    let try_version = version.is_some() && ms(clock.now()) >= probe.refused_until;
    let mut res = post(try_version).await;
    if try_version && res.as_ref().is_some_and(|r| r.status == 400) {
        probe.refused_until = ms(clock.now()) + PRESENCE_VERSION_REPROBE_MS;
        res = post(false).await;
    }
    let Some(res) = res else {
        return PresenceAnswer::Silent;
    };
    let answer = presence_answer(res.status, &res.body_text());
    match answer {
        PresenceAnswer::Free => mark_free_mode(paths, clock.now()),
        PresenceAnswer::Pro => clear_free_mode(paths),
        PresenceAnswer::Gone | PresenceAnswer::Silent => {}
    }
    answer
}

#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far below 2^53"
)]
const fn ms(t: UnixMillis) -> f64 {
    t.0 as f64
}

/// The loop's own state, owned by its task and handed back to [`Presence::stop`] for the last clear.
#[derive(Debug)]
struct PresenceLoop {
    client: RelayClient,
    paths: StatePaths,
    clock: Clock,
    times: PresenceTimes,
    probe: VersionProbe,
    /// The last state the server ACCEPTED.
    sent_key: Option<String>,
    /// When the last attempt ENDED (its answer, error or timeout; after the resend for a refused probe).
    last_attempt_at: Option<f64>,
    gone: mpsc::Sender<PairingId>,
    /// The records' presence facts, each reused while its file is unchanged. BOUND: pruned to every
    /// check's listing.
    files: ParsedFiles<PresenceRecord>,
    /// The same for the rows the app cannot draw yet (`helper/waiting.rs`).
    waiting_files: ParsedFiles<PresenceRecord>,
    /// Codex's verdict on Nomo's hooks, re-hashed only when its signals change (one entry).
    codex: TrustWatch,
}

impl PresenceLoop {
    /// One check: read the records, POST when due. An unpaired computer sends nothing.
    async fn tick(&mut self) {
        let dir = self.paths.sessions_dir();
        let waiting_dir = self.paths.sessions_waiting_dir();
        let mut files = std::mem::take(&mut self.files);
        let mut waiting_files = std::mem::take(&mut self.waiting_files);
        let mut codex = std::mem::take(&mut self.codex);
        let at = self.clock.now();
        let Ok((records, files, waiting_files, codex, verdict)) =
            tokio::task::spawn_blocking(move || {
                let mut records = read_presence_records(&dir, &mut files);
                records.extend(read_waiting_records(&waiting_dir, &mut waiting_files));
                // A few stats; the full plugin-folder hash only when one of them changed (NOM-290).
                let verdict = codex.current(at);
                (records, files, waiting_files, codex, verdict)
            })
            .await
        else {
            return; // the read task died (its parsed files with it): nothing honest to send this check
        };
        self.files = files;
        self.waiting_files = waiting_files;
        self.codex = codex;
        let state = build_presence(&records);
        // The version rotation never triggers a POST of its own: it is not in the key.
        let Some(state_key) = state.key() else { return };
        let key = change_key(&state_key, verdict);
        let now = ms(self.clock.now());
        if !presence_due(
            &key,
            self.sent_key.as_deref(),
            self.last_attempt_at,
            now,
            &self.times,
        ) {
            return;
        }
        let Some(config) = load_config(&self.paths) else {
            return;
        };
        let version = presence_version(&records, now, self.times.every_ms);
        self.attempt(&config, &state, key, version, Some(verdict))
            .await;
    }

    /// One POST and its bookkeeping (`attempt` + the helper's `onResult`).
    async fn attempt(
        &mut self,
        config: &Config,
        state: &PresenceState,
        key: String,
        version: Option<PresenceVersion<'_>>,
        codex: Option<CodexHooks>,
    ) {
        let answer = send_presence(
            &self.client,
            config,
            &self.paths,
            state,
            version,
            codex,
            &mut self.probe,
            self.clock,
        )
        .await;
        // From the end, not the start: the server stores the POST it answers, so timing the next one from
        // the start would let a slow request (or a 400 probe and its resend) eat into the server's 25 s gate
        // and the 60 s heartbeat.
        self.last_attempt_at = Some(ms(self.clock.now()));
        match answer {
            PresenceAnswer::Pro | PresenceAnswer::Free => {
                self.sent_key = Some(key);
                // Any tier answer proves the pairing alive.
                reset_gone_strikes(&self.paths);
            }
            PresenceAnswer::Gone => {
                // Retry at the gap: a real revoke reaches its second strike fast.
                self.sent_key = None;
                // The run loop owns the strike, so the pairing id travels to its task. A full queue
                // already holds a strike for this pairing (see GONE_QUEUE).
                let _ = self.gone.try_send(config.pairing_id.clone());
            }
            PresenceAnswer::Silent => {}
        }
    }

    async fn run(mut self, mut stop: oneshot::Receiver<()>, first: oneshot::Sender<()>) -> Self {
        let mut interval =
            tokio::time::interval(Duration::from_secs_f64(self.times.check_ms / 1000.0));
        // A check that outlasts the interval skips the ticks it missed (overlapping ticks are skipped).
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // The check at start runs before stop is ever looked at (TypeScript calls `tick()` inside
        // `startPresenceLoop`, so its stopper always awaits it): a `--sweep-once` helper that stops at
        // once still sends its one presence. `interval`'s first tick is immediate; this is it.
        interval.tick().await;
        self.tick().await;
        let _ = first.send(()); // Err only when nobody waits for it
        loop {
            tokio::select! {
                biased;
                // Stop, or the handle was dropped. A check in flight finishes first: this arm is only
                // polled between checks.
                _ = &mut stop => break,
                _ = interval.tick() => self.tick().await,
            }
        }
        self
    }
}

/// The running presence loop (`startPresenceLoop`'s stopper plus the helper's `presenceGoneFor`).
#[derive(Debug)]
pub struct Presence {
    gone: mpsc::Receiver<PairingId>,
    /// Resolves once the check at start has answered (`--sweep-once` waits on it); `None` once seen.
    first: Option<oneshot::Receiver<()>>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<PresenceLoop>>,
}

impl Presence {
    /// Start the loop: a check at once, then every 5 s (scaled by `NOMO_TIME_SCALE`). Must be called
    /// inside the helper's Tokio runtime (it spawns the loop task).
    pub fn start(
        paths: &StatePaths,
        seams: &Seams,
        client: RelayClient,
        codex_home: std::path::PathBuf,
    ) -> Self {
        let (gone_tx, gone) = mpsc::channel(GONE_QUEUE);
        let (stop_tx, stop_rx) = oneshot::channel();
        let (first_tx, first_rx) = oneshot::channel();
        let state = PresenceLoop {
            client,
            // The loop task owns its copy for its lifetime; the run loop keeps its own.
            paths: paths.clone(),
            clock: seams.clock,
            times: PresenceTimes::scaled_by(seams.time_scale),
            probe: VersionProbe::default(),
            sent_key: None,
            last_attempt_at: None,
            gone: gone_tx,
            files: ParsedFiles::default(),
            waiting_files: ParsedFiles::default(),
            codex: TrustWatch::new(codex_home),
        };
        Presence {
            gone,
            first: Some(first_rx),
            stop: Some(stop_tx),
            task: Some(tokio::spawn(state.run(stop_rx, first_tx))),
        }
    }

    /// The pairing the most recent gone answer since the last call was for, taken (`presenceGoneFor`).
    pub fn take_gone(&mut self) -> Option<PairingId> {
        let mut last = None;
        while let Ok(pairing) = self.gone.try_recv() {
            last = Some(pairing);
        }
        last
    }

    /// Wait until the check at start has answered (or its task ended). Returns at once afterwards.
    pub async fn first_check_done(&mut self) {
        if let Some(first) = self.first.take() {
            let _ = first.await; // Err: the loop task ended without a check, nothing to wait for
        }
    }

    /// Stop: no more checks, the one in flight awaited. Then, when the server still holds a non-empty
    /// presence, the config loads and `should_clear()` says yes, one last empty presence (no version) so
    /// the phone stops saying "Claude is coding" now instead of at the server's 180 s expiry.
    /// `should_clear` is asked at the LAST moment, right before that POST: a successor helper that started
    /// meanwhile owns presence, and an empty one would clobber its "coding". Bounded by the 5 s request
    /// timeout. Idempotent.
    pub async fn stop(&mut self, should_clear: &dyn Fn() -> bool) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(()); // Err only when the task already ended
        }
        let Some(task) = self.task.take() else { return };
        let Ok(mut state) = task.await else {
            return; // the loop task died: there is no accepted state to clear
        };
        if state
            .sent_key
            .as_deref()
            .is_none_or(|k| state_part(k) == EMPTY_KEY)
        {
            return;
        }
        let Some(config) = load_config(&state.paths) else {
            return;
        };
        if should_clear() {
            let empty = PresenceState {
                coding: Vec::new(),
                waiting: false,
            };
            // No Codex header: this ping says nothing about Codex, so the worker keeps what it holds.
            state
                .attempt(&config, &empty, EMPTY_KEY.to_owned(), None, None)
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    #[cfg(unix)]
    use crate::base::tier::is_free_mode;
    use crate::crypto::vectors::{rows, str_at};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    #[cfg(unix)]
    use std::sync::Arc;
    #[cfg(unix)]
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc as std_mpsc;

    const PAIRING: &str = "0123456789abcdef0123456789abcdef";

    fn rec(json: &str) -> PresenceRecord {
        parse_presence_record(json).unwrap()
    }

    #[test]
    fn presence_version_vectors() {
        for r in rows("ledger-misc-presence.json") {
            let name = str_at(&r, "/name");
            let records: Vec<PresenceRecord> = r["input"]["records"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| rec(&v.to_string()))
                .collect();
            let now = r["input"]["now"].as_f64().unwrap();
            match presence_version(&records, now, PRESENCE_EVERY_MS) {
                None => assert!(r["expected"].is_null(), "{name}"),
                Some(v) => {
                    assert_eq!(v.agent, str_at(&r, "/expected/agent"), "{name}");
                    assert_eq!(
                        v.plugin_version,
                        str_at(&r, "/expected/pluginVersion"),
                        "{name}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_codex_verdict_flip_alone_is_due_at_the_gap_and_an_empty_state_stays_empty() {
        let times = PresenceTimes::scaled_by(1.0);
        let trusted = change_key(EMPTY_KEY, CodexHooks::Trusted);
        let paused = change_key(EMPTY_KEY, CodexHooks::NeedsRetrust);
        assert_ne!(trusted, paused);
        // Accepted and unchanged: not before the heartbeat. Flipped: due at the 27 s gap, both ways.
        assert!(!presence_due(
            &trusted,
            Some(&trusted),
            Some(0.0),
            times.min_gap_ms,
            &times
        ));
        assert!(presence_due(
            &paused,
            Some(&trusted),
            Some(0.0),
            times.min_gap_ms,
            &times
        ));
        assert!(presence_due(
            &trusted,
            Some(&paused),
            Some(0.0),
            times.min_gap_ms,
            &times
        ));
        // The clear-on-stop test reads only the state part.
        assert_eq!(state_part(&paused), EMPTY_KEY);
        assert_eq!(state_part(EMPTY_KEY), EMPTY_KEY);
    }

    #[test]
    fn build_presence_lists_each_agent_once_and_sets_waiting() {
        assert_eq!(build_presence(&[]).key().unwrap(), EMPTY_KEY);
        let p = build_presence(&[
            rec(r#"{"lastEvent":"working"}"#),
            rec(r#"{"agent":"claude","lastEvent":"working"}"#),
            rec(r#"{"agent":"codex","lastEvent":"needsAttention"}"#),
            rec(r#"{"agent":"opencode","lastEvent":"done"}"#),
            rec(r#"{"agent":"cursor","lastEvent":"working","op":"done"}"#),
            rec(r#"{"agent":"","lastEvent":"working"}"#),
        ]);
        assert_eq!(p.coding, ["claude", "codex"]);
        assert!(p.waiting);
        assert!(!build_presence(&[rec(r#"{"agent":"devin","lastEvent":"working"}"#)]).waiting);
        let many: Vec<_> = (0..10)
            .map(|i| rec(&format!(r#"{{"agent":"a{i}","lastEvent":"working"}}"#)))
            .collect();
        assert_eq!(build_presence(&many).coding.len(), 8);
        // A record that is not an object is skipped, never half-read (plan D47).
        assert!(parse_presence_record("null").is_none());
        assert!(parse_presence_record("[1]").is_none());
    }

    #[test]
    fn presence_due_rules() {
        let t = PresenceTimes::scaled_by(1.0);
        let at = 1_000_000.0;
        assert!(presence_due("a", None, None, at, &t));
        let gap = PRESENCE_MIN_GAP_MS;
        let every = PRESENCE_EVERY_MS;
        assert!(!presence_due("b", Some("a"), Some(at), at + gap - 1.0, &t));
        assert!(presence_due("b", Some("a"), Some(at), at + gap, &t));
        assert!(!presence_due(
            "a",
            Some("a"),
            Some(at),
            at + every - 1.0,
            &t
        ));
        assert!(presence_due("a", Some("a"), Some(at), at + every, &t));
        let fast = PresenceTimes::scaled_by(0.01);
        assert_eq!(
            (fast.every_ms, fast.check_ms, fast.min_gap_ms),
            (600.0, 50.0, 270.0)
        );
    }

    #[test]
    fn answers() {
        use PresenceAnswer::{Free, Gone, Pro, Silent};
        for (status, body, want) in [
            (200, r#"{"ok":true,"tier":"free"}"#, Free),
            (200, r#"{"ok":true,"tier":"pro"}"#, Pro),
            (200, r#"{"ok":true}"#, Silent),
            (200, "not json", Silent),
            (200, "null", Silent),
            (403, r#"{"error":"entitlement suspended"}"#, Free),
            (403, r#"{"error":"forbidden"}"#, Silent),
            (404, r#"{"error":"not found"}"#, Gone),
            (410, r#"{"error":"gone"}"#, Gone),
            (404, "404 Not Found", Silent),
            (409, r#"{"error":"pairing not claimed"}"#, Silent),
            (429, "{}", Silent),
            (500, "{}", Silent),
        ] {
            assert_eq!(presence_answer(status, body), want, "{status} {body}");
        }
    }

    /// A fake relay on 127.0.0.1 (never the real relay): each request's (head, body) is reported, and
    /// `reply(body)` decides the answer. Serves until the test drops the receiver.
    fn fake_relay(
        reply: impl Fn(&str) -> (u16, String) + Send + 'static,
    ) -> (String, std_mpsc::Receiver<(Vec<String>, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std_mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = Vec::new();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let line = line.trim_end().to_owned();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                        length = v.parse().unwrap();
                    }
                    head.push(line);
                }
                let mut buf = vec![0; length];
                reader.read_exact(&mut buf).unwrap();
                let body = String::from_utf8(buf).unwrap();
                let (status, text) = reply(&body);
                let mut stream = stream;
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
                if tx.send((head, body)).is_err() {
                    return;
                }
            }
        });
        (url, rx)
    }

    fn config_json(url: &str) -> String {
        format!(
            r#"{{"url":"{url}","pairingId":"{PAIRING}","pcSecret":"s3cret","e2eKeyB64":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}}"#
        )
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[cfg(unix)] // Windows: uses this module's Unix-only test helpers
    #[test]
    fn send_presence_headers_body_and_tier() {
        let (url, seen) = fake_relay(|_| (200, r#"{"ok":true,"tier":"free"}"#.into()));
        let dir = TestDir::new("presence-send");
        let paths = StatePaths::at(dir.path());
        let config = crate::base::config::parse_config(&config_json(&url)).unwrap();
        let state = PresenceState {
            coding: vec!["codex".into()],
            waiting: true,
        };
        let mut probe = VersionProbe::default();
        let answer = rt().block_on(send_presence(
            &RelayClient::new().unwrap(),
            &config,
            &paths,
            &state,
            None,
            Some(CodexHooks::NeedsRetrust),
            &mut probe,
            Clock::real(),
        ));
        assert_eq!(answer, PresenceAnswer::Free);
        assert!(is_free_mode(&paths, Clock::real().now()));
        let (head, body) = seen.recv().unwrap();
        assert_eq!(head[0], "POST /v1/cc/presence HTTP/1.1");
        let names: Vec<String> = head[1..]
            .iter()
            .map(|h| h.split(':').next().unwrap().to_ascii_lowercase())
            .filter(|h| h.starts_with("x-cc") || h == "content-type")
            .collect();
        assert_eq!(
            names,
            [
                "content-type",
                "x-cc-pairing",
                "x-cc-auth",
                "x-cc-version",
                "x-cc-os",
                "x-cc-codex-hooks"
            ]
        );
        assert!(head.contains(&"x-cc-codex-hooks: needs-retrust".to_owned()));
        assert!(head.contains(&"x-cc-auth: s3cret".to_owned()));
        assert_eq!(body, r#"{"coding":["codex"],"waiting":true}"#);
    }

    #[test]
    fn an_older_workers_400_drops_the_version_keys_until_the_reprobe() {
        let (url, seen) = fake_relay(|body| {
            if body.contains("\"agent\"") {
                (400, "{}".into())
            } else {
                (200, r#"{"ok":true,"tier":"pro"}"#.into())
            }
        });
        let dir = TestDir::new("presence-400");
        let paths = StatePaths::at(dir.path());
        let config = crate::base::config::parse_config(&config_json(&url)).unwrap();
        let client = RelayClient::new().unwrap();
        let state = PresenceState {
            coding: vec![],
            waiting: false,
        };
        let v = PresenceVersion {
            agent: "claude",
            plugin_version: "2.5.3",
        };
        let mut probe = VersionProbe::default();
        let runtime = rt();
        let mut send = |clock: Clock| {
            runtime.block_on(send_presence(
                &client,
                &config,
                &paths,
                &state,
                Some(v),
                None,
                &mut probe,
                clock,
            ))
        };
        let start = Clock::starting_at(Some(1000.0));
        assert_eq!(send(start), PresenceAnswer::Pro);
        assert_eq!(send(start), PresenceAnswer::Pro);
        send(Clock::starting_at(Some(
            1000.0 + PRESENCE_VERSION_REPROBE_MS + 60_000.0,
        )));
        let bodies: Vec<bool> = (0..5)
            .map(|_| seen.recv().unwrap().1.contains("\"agent\""))
            .collect();
        assert_eq!(bodies, [true, false, false, true, false]);
    }

    #[test]
    fn version_keys_ride_after_coding_and_waiting() {
        let (url, seen) = fake_relay(|_| (200, r#"{"tier":"pro"}"#.into()));
        let dir = TestDir::new("presence-version");
        let paths = StatePaths::at(dir.path());
        let mut probe = VersionProbe::default();
        rt().block_on(send_presence(
            &RelayClient::new().unwrap(),
            &crate::base::config::parse_config(&config_json(&url)).unwrap(),
            &paths,
            &PresenceState {
                coding: vec!["opencode".into()],
                waiting: false,
            },
            Some(PresenceVersion {
                agent: "opencode",
                plugin_version: "2.5.3",
            }),
            None,
            &mut probe,
            Clock::real(),
        ));
        assert_eq!(
            seen.recv().unwrap().1,
            r#"{"coding":["opencode"],"waiting":false,"agent":"opencode","pluginVersion":"2.5.3"}"#
        );
    }

    /// A row the app cannot draw yet counts as coding, and never says that somebody is being waited for.
    #[test]
    fn a_row_that_waits_for_the_app_counts_as_coding() {
        let dir = TestDir::new("presence-waiting");
        let row = r#"{"agent":"muse","op":"update","lastEvent":"needsAttention"}"#;
        std::fs::write(dir.path().join("s1.json"), row).unwrap();
        let records = read_waiting_records(dir.path(), &mut ParsedFiles::default());
        let state = build_presence(&records);
        assert_eq!(
            (state.coding, state.waiting),
            (vec!["muse".to_owned()], false)
        );
    }

    fn seams_scaled() -> Seams {
        // check 50 ms, gap 270 ms, heartbeat 600 ms
        Seams::from_env(&|k: &str| (k == "NOMO_TIME_SCALE").then(|| "0.01".to_owned()))
    }

    /// The next request the fake relay saw, waited for off the runtime thread.
    #[cfg(unix)]
    async fn next_body(
        seen: std_mpsc::Receiver<(Vec<String>, String)>,
    ) -> (String, std_mpsc::Receiver<(Vec<String>, String)>) {
        tokio::task::spawn_blocking(move || {
            let body = seen.recv_timeout(Duration::from_secs(10)).unwrap().1;
            (body, seen)
        })
        .await
        .unwrap()
    }

    /// A state dir paired with the fake relay at `url`.
    #[cfg(unix)]
    fn paired_dir(tag: &str, url: &str) -> (TestDir, StatePaths) {
        let dir = TestDir::new(tag);
        let paths = StatePaths::at(dir.path());
        std::fs::create_dir_all(paths.sessions_dir()).unwrap();
        std::fs::write(paths.config(), config_json(url)).unwrap();
        (dir, paths)
    }

    #[cfg(unix)] // Windows: uses this module's Unix-only test helpers
    #[test]
    fn the_loop_pings_at_start_reports_gone_and_clears_on_an_idle_stop() {
        let gone = Arc::new(AtomicBool::new(false));
        let gone_flag = Arc::clone(&gone);
        let (url, seen) = fake_relay(move |_| {
            if gone_flag.load(Ordering::SeqCst) {
                (404, r#"{"error":"not found"}"#.into())
            } else {
                (200, r#"{"ok":true,"tier":"pro"}"#.into())
            }
        });
        let (_dir, paths) = paired_dir("presence-loop", &url);
        let sessions = paths.sessions_dir();
        std::fs::write(
            sessions.join("s1.json"),
            r#"{"pid":1,"lastEvent":"working","pluginVersion":"2.5.4"}"#,
        )
        .unwrap();
        std::fs::write(paths.gone_strikes(), r#"{"pairingId":"x","n":1}"#).unwrap();
        rt().block_on(async {
            let mut presence = Presence::start(
                &paths,
                &seams_scaled(),
                RelayClient::new().unwrap(),
                paths.root().join("no-codex"),
            );
            // The first check POSTs at once, version keys and all; a tier answer clears the strikes.
            let (first, seen) = next_body(seen).await;
            assert_eq!(
                first,
                r#"{"coding":["claude"],"waiting":false,"agent":"claude","pluginVersion":"2.5.4"}"#
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(!paths.gone_strikes().exists());
            assert_eq!(presence.take_gone(), None);

            // A change after the gap goes out; this time the pairing is gone.
            gone.store(true, Ordering::SeqCst);
            std::fs::remove_file(sessions.join("s1.json")).unwrap();
            let (second, seen) = next_body(seen).await;
            assert_eq!(second, EMPTY_KEY);
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(
                presence.take_gone().map(|p| p.as_str().to_owned()),
                Some(PAIRING.to_owned())
            );
            assert_eq!(presence.take_gone(), None, "taken once");

            // A pro answer again, then an idle stop: the server holds "coding", so it is cleared — and
            // the predicate is asked exactly once.
            gone.store(false, Ordering::SeqCst);
            std::fs::write(
                sessions.join("s2.json"),
                r#"{"pid":1,"lastEvent":"needsAttention"}"#,
            )
            .unwrap();
            let (third, seen) = next_body(seen).await;
            assert_eq!(third, r#"{"coding":["claude"],"waiting":true}"#);
            tokio::time::sleep(Duration::from_millis(30)).await;
            let asked = std::cell::Cell::new(0);
            presence
                .stop(&|| {
                    asked.set(asked.get() + 1);
                    true
                })
                .await;
            assert_eq!(asked.get(), 1);
            let (last, _seen) = next_body(seen).await;
            assert_eq!(last, EMPTY_KEY);
            presence.stop(&|| true).await; // idempotent: nothing more
        });
    }

    #[cfg(unix)] // Windows: uses this module's Unix-only test helpers
    #[test]
    fn a_stop_that_should_not_clear_sends_nothing() {
        let (url, seen) = fake_relay(|_| (200, r#"{"tier":"pro"}"#.into()));
        let (_dir, paths) = paired_dir("presence-noclear", &url);
        std::fs::write(
            paths.sessions_dir().join("s1.json"),
            r#"{"lastEvent":"working"}"#,
        )
        .unwrap();
        rt().block_on(async {
            let mut presence = Presence::start(
                &paths,
                &seams_scaled(),
                RelayClient::new().unwrap(),
                paths.root().join("no-codex"),
            );
            let (_, seen) = next_body(seen).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            presence.stop(&|| false).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(seen.try_recv().is_err(), "no clear over a successor");
        });
    }

    #[test]
    fn an_unpaired_computer_sends_nothing() {
        let (_url, seen) = fake_relay(|_| (200, r#"{"tier":"pro"}"#.into()));
        let dir = TestDir::new("presence-unpaired");
        let paths = StatePaths::at(dir.path());
        rt().block_on(async {
            let mut presence = Presence::start(
                &paths,
                &seams_scaled(),
                RelayClient::new().unwrap(),
                paths.root().join("no-codex"),
            );
            tokio::time::sleep(Duration::from_millis(150)).await;
            presence.stop(&|| true).await;
        });
        assert!(seen.try_recv().is_err());
    }
}
