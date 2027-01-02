//! The usage collector (NOM-307; no TypeScript original): the helper asks each provider's own tool for the
//! account's usage limits and sends the reading to the phone sealed (`blob.rs`). One adapter per provider
//! (an enum and a `match`, no registry): Antigravity's `agy usage --json` (`antigravity.rs`) and Muse Code's
//! `muse usage --json` (`muse.rs`), Claude Code and Codex later. One child at a time, locked down
//! (`sandbox.rs`).
//!
//! NEVER IN A HOOK: only the helper runs it, as its own task, so no agent ever waits for a read. And only
//! while the helper runs (an agent session open, and its idle grace after): a quiet computer stops
//! updating, and the phone shows the reading's age.
//!
//! Cadence (pure functions below, unit-tested): every 15 min while the provider was used in the last 2 h,
//! else every 3 h, plus once right after a bucket's reset time passes; a missing or too-old tool once a day
//! (at once when its binary changes); failures back off 15 min → 30 → 1 h … 6 h (signed out: at most 1 h,
//! so signing back in shows within the hour). Never two scheduled reads within 5 min (the phone's refresh
//! has its own once-a-minute limit). An upload goes out when the reading changed (numbers, state, version,
//! machine name or id, never a timestamp), 3 h after the last one, or on the phone's refresh. A provider whose tool is not installed is left out of the blob (no card for a tool the
//! user never set up). The `no-usage` file turns it all off (one empty upload says so).

pub mod antigravity;
pub mod blob;
pub mod muse;
pub mod sandbox;
pub mod tool;

use std::path::Path;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::base::config::{Config, load_config};
use crate::base::fsx::{MODE_OWNER_ONLY, atomic_write, flag_exists, read_limited};
use crate::base::json::to_js_json;
use crate::base::paths::{StatePaths, home_text, process_env};
use crate::base::seams::{Seams, scaled};
use crate::base::trace::TraceFile;
use crate::wire::relay::RelayClient;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
/// Read this often while the provider was used within [`USED_WINDOW_MS`].
pub const ACTIVE_EVERY_MS: i64 = 15 * MINUTE_MS;
pub const USED_WINDOW_MS: i64 = 2 * HOUR_MS;
/// Read this often otherwise.
pub const IDLE_EVERY_MS: i64 = 3 * HOUR_MS;
/// A missing or too-old tool is looked at again this often (and at once when its binary changes).
pub const ABSENT_EVERY_MS: i64 = 24 * HOUR_MS;
/// The failure back-off: the first wait, doubled per failure, capped.
pub const BACKOFF_FIRST_MS: i64 = 15 * MINUTE_MS;
pub const BACKOFF_MAX_MS: i64 = 6 * HOUR_MS;
/// Signed out, the back-off stops here: signing back in shows within the hour even without a refresh (and
/// at the next wake once the `agy` CLI was launched after the signed-out read, [`cli_launched_since`]).
pub const SIGNED_OUT_BACKOFF_MAX_MS: i64 = HOUR_MS;
/// The tool works but had no numbers yet: they come with the next use, so the back-off stops here.
pub const NO_DATA_BACKOFF_MAX_MS: i64 = HOUR_MS;
/// Never two scheduled reads closer than this, whatever asks (a reset time, a changed binary).
pub const MIN_READ_GAP_MS: i64 = 5 * MINUTE_MS;
/// An unchanged reading is uploaded again after this long, so the phone can tell "quiet" from "gone".
pub const HEARTBEAT_MS: i64 = 3 * HOUR_MS;
/// A read right after a reset time passes waits this much longer, so the provider has rolled the window.
pub const RESET_GRACE_MS: i64 = MINUTE_MS;
/// The loop looks again at least this often ("was it used lately?" changes while it sleeps).
pub const WAKE_MAX_MS: i64 = 15 * MINUTE_MS;
/// Every string the collector keeps or sends is cut to this many characters.
pub const STR_MAX: usize = 64;
/// A larger state file is not read (the collector starts over: it only costs one read).
const STATE_FILE_MAX: usize = 64 * 1024;

/// `s` cut to [`STR_MAX`] characters (on a character boundary).
pub fn bounded_str(s: &str) -> String {
    s.chars().take(STR_MAX).collect()
}

/// The providers a computer can read. Adding Claude Code or Codex = a variant, its adapter file, and an
/// arm in each `match`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Antigravity,
    Muse,
}

impl Provider {
    pub const ALL: [Provider; 2] = [Provider::Antigravity, Provider::Muse];

    /// The blob's `p`.
    pub const fn id(self) -> &'static str {
        match self {
            Provider::Antigravity => "antigravity",
            Provider::Muse => "muse",
        }
    }

    /// The blob's `src`: how the reading was taken.
    pub const fn source(self) -> &'static str {
        match self {
            Provider::Antigravity => "agy-usage",
            Provider::Muse => "muse-usage",
        }
    }

    /// When the provider was last used (epoch ms), for the cadence.
    fn last_used(self, paths: &StatePaths, home: &str) -> Option<i64> {
        match self {
            Provider::Antigravity => antigravity::last_used(paths, home),
            Provider::Muse => muse::last_used(&process_env),
        }
    }

    /// When the provider's own CLI was last launched (epoch ms), the sign-in signal for a signed-out read.
    fn cli_launched_at(self, home: &str) -> Option<i64> {
        match self {
            Provider::Antigravity => antigravity::cli_launched_at(home),
            Provider::Muse => muse::cli_launched_at(&process_env),
        }
    }

    /// The binary a read would run now, to notice an install, update or removal between reads.
    fn binary(self, env: &dyn Fn(&str) -> Option<String>) -> Option<BinId> {
        match self {
            Provider::Antigravity => antigravity::locate(env).and_then(|bin| BinId::of(&bin)),
            Provider::Muse => muse::locate(env).and_then(|bin| muse::installed(&bin)),
        }
    }

    async fn read(
        self,
        cache: &mut VersionCache,
        tmp: &Path,
        env: &dyn Fn(&str) -> Option<String>,
        note: &dyn Fn(sandbox::Note),
    ) -> Read {
        match self {
            Provider::Antigravity => antigravity::read(cache, tmp, env, note).await,
            Provider::Muse => muse::read(cache, tmp, env, note).await,
        }
    }
}

/// The blob's `state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReadState {
    Ok,
    NotInstalled,
    TooOld,
    SignedOut,
    Error,
}

/// The blob's `why` (with `error` only): a short code for diagnostics, never shown as is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    Timeout,
    Exit,
    BadJson,
    Status,
    TooLarge,
    Spawn,
    /// The tool answered that it has no numbers right now.
    NoData,
    /// The tool answered that the account has no allowance to report.
    NoAllowance,
}

/// One limit: the provider's raw id (the app maps it), its window, the fraction left (0…1), the reset time
/// as the tool printed it, and the tool's display name (last on purpose: the schema appends).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bucket {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Limits that share a quota.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub buckets: Vec<Bucket>,
}

/// What one read found.
#[derive(Debug, Clone, PartialEq)]
pub struct Read {
    pub state: ReadState,
    pub why: Option<Why>,
    /// The tool's version, when known.
    pub ver: Option<String>,
    /// The numbers (`ok` only).
    pub groups: Vec<Group>,
    /// The plan's name, when the tool prints one (`ok` only).
    pub plan: Option<String>,
    /// When the numbers are from (epoch ms), when the tool says; otherwise they are from the read itself.
    pub at: Option<i64>,
}

impl Read {
    pub fn ok(groups: Vec<Group>) -> Self {
        Read {
            state: ReadState::Ok,
            why: None,
            ver: None,
            groups,
            plan: None,
            at: None,
        }
    }

    pub fn failed(state: ReadState, why: Option<Why>, ver: Option<String>) -> Self {
        Read {
            state,
            why,
            ver,
            groups: Vec::new(),
            plan: None,
            at: None,
        }
    }
}

/// Which file a cached version belongs to: the path, size and mtime (after links), so an update or
/// reinstall is noticed without running the tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinId {
    pub path: String,
    pub len: u64,
    pub mtime: i64,
}

impl BinId {
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(BinId {
            path: path.to_str()?.to_owned(),
            len: meta.len(),
            mtime: tool::system_ms(meta.modified().ok()?)?,
        })
    }
}

/// The tool's version, checked once per binary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VersionCache {
    pub bin: Option<BinId>,
    pub ver: Option<String>,
}

impl VersionCache {
    /// The cached version when it belongs to `bin`.
    pub fn version_for(&self, bin: &BinId) -> Option<&str> {
        self.ver
            .as_deref()
            .filter(|_| self.bin.as_ref() == Some(bin))
    }
}

/// The version `spec` (`<tool> --version`) prints, asked once per install: `cache` keeps it for `id`.
/// `name`: what the tool's own answer starts with, when another program may have its file name. `Ok(None)`:
/// it is such a program, and must not be asked anything else. `cache` then keeps `id` alone, so it is looked
/// at again as a missing tool is: once a day, or when it changes.
///
/// # Errors
///
/// The `why` of a run that failed or printed no version.
async fn tool_version(
    cache: &mut VersionCache,
    id: BinId,
    spec: &sandbox::ChildSpec<'_>,
    name: Option<&str>,
    tmp: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    note: &dyn Fn(sandbox::Note),
) -> Result<Option<String>, Why> {
    if let Some(ver) = cache.version_for(&id) {
        return Ok(Some(ver.to_owned()));
    }
    let out = sandbox::run_sandboxed(spec, tmp, env, note)
        .await
        .map_err(tool::run_why)?;
    let text = String::from_utf8_lossy(&out.stdout);
    let ran = out.code == Some(0);
    // A failed run tells nothing of a tool that gave its name before (a broken update): that is an error.
    if name.is_some_and(|name| !text.starts_with(name)) && (ran || cache.ver.is_none()) {
        *cache = VersionCache {
            bin: Some(id),
            ver: None,
        };
        return Ok(None);
    }
    if !ran {
        return Err(Why::Exit);
    }
    let (_, ver) = tool::parse_version(&text).ok_or(Why::BadJson)?;
    let ver = bounded_str(ver);
    // Cloned on purpose: the cache keeps it across reads and the reading carries it (a few bytes).
    *cache = VersionCache {
        bin: Some(id),
        ver: Some(ver.clone()),
    };
    Ok(Some(ver))
}

/// One provider's cadence and last reading, kept in `usage-state.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderState {
    /// The last read attempt (epoch ms), whatever came of it.
    pub checked: Option<i64>,
    pub state: Option<ReadState>,
    pub why: Option<Why>,
    pub ver: Option<String>,
    /// Failures in a row (the back-off step); a success or a terminal state resets it.
    pub fails: u32,
    /// When the numbers below were read.
    pub at: Option<i64>,
    /// The last good numbers (kept through an `error`, dropped on any other failure).
    pub groups: Vec<Group>,
    /// The plan those numbers are for, when the tool names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    pub cache: VersionCache,
}

impl ProviderState {
    /// Record what a read at `now` found.
    pub fn apply(&mut self, read: Read, now: i64) {
        self.checked = Some(now);
        self.state = Some(read.state);
        self.why = read.why;
        if read.ver.is_some() || read.state == ReadState::NotInstalled {
            self.ver = read.ver;
        }
        match read.state {
            ReadState::Ok => {
                self.fails = 0;
                self.at = Some(read.at.map_or(now, |at| at.min(now)));
                self.groups = read.groups;
                self.plan = read.plan;
            }
            ReadState::Error => self.fails = self.fails.saturating_add(1),
            ReadState::SignedOut => {
                self.fails = self.fails.saturating_add(1);
                self.forget_numbers();
            }
            ReadState::NotInstalled | ReadState::TooOld => {
                self.fails = 0;
                self.forget_numbers();
            }
        }
    }

    fn forget_numbers(&mut self) {
        self.at = None;
        self.groups.clear();
        self.plan = None;
    }

    /// Re-apply the parser's caps to numbers read back from disk (the file is ours, but a hostile input).
    fn bound(&mut self) {
        use antigravity::{BUCKETS_MAX, BUCKETS_PER_GROUP_MAX, GROUPS_MAX};
        self.groups.truncate(GROUPS_MAX);
        let mut left = BUCKETS_MAX;
        for g in &mut self.groups {
            g.name = bounded_str(&g.name);
            g.buckets.truncate(BUCKETS_PER_GROUP_MAX.min(left));
            left -= g.buckets.len();
            for b in &mut g.buckets {
                for s in [&mut b.window, &mut b.resets, &mut b.name]
                    .into_iter()
                    .flatten()
                {
                    *s = bounded_str(s);
                }
                b.id = bounded_str(&b.id);
                b.left = b.left.filter(|f| (0.0..=1.0).contains(f));
            }
        }
        self.groups.retain(|g| !g.buckets.is_empty());
        self.ver = self.ver.as_deref().map(bounded_str);
        self.plan = self.plan.as_deref().map(bounded_str);
        self.cache.ver = self.cache.ver.as_deref().map(bounded_str);
    }
}

/// The last upload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UploadState {
    /// The last ACCEPTED upload (epoch ms), its hash and the pairing it went to.
    pub at: Option<i64>,
    pub hash: Option<String>,
    pub pairing: Option<String>,
    /// The last attempt, the relay's answer (`None`: no answer came) and the pairing it was for.
    pub tried: Option<i64>,
    pub status: Option<u16>,
    pub tried_pairing: Option<String>,
    /// The opted-out (empty) blob is up: nothing more until the `no-usage` file goes.
    pub off: bool,
    /// The last blob's `gen`, so the next one is later even when the wall clock stepped back.
    pub generated: Option<i64>,
}

/// `usage-state.json` (0600): every provider's state and the last upload. Read whole; a missing, damaged or
/// oversized file starts over (it costs one read).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UsageState {
    pub antigravity: ProviderState,
    pub muse: ProviderState,
    pub upload: UploadState,
}

impl UsageState {
    pub fn parse(text: &str) -> Self {
        let mut state: UsageState = serde_json::from_str(text).unwrap_or_default();
        state.antigravity.bound();
        state.muse.bound();
        state
    }

    pub fn load(path: &Path) -> Self {
        read_limited(path, STATE_FILE_MAX)
            .map_or_else(|_| UsageState::default(), |t| Self::parse(&t))
    }

    /// # Errors
    ///
    /// The atomic write's error.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = to_js_json(self).map_err(std::io::Error::other)?;
        atomic_write(path, text.as_bytes(), Some(MODE_OWNER_ONLY))
    }

    pub fn provider(&self, p: Provider) -> &ProviderState {
        match p {
            Provider::Antigravity => &self.antigravity,
            Provider::Muse => &self.muse,
        }
    }

    fn provider_mut(&mut self, p: Provider) -> &mut ProviderState {
        match p {
            Provider::Antigravity => &mut self.antigravity,
            Provider::Muse => &mut self.muse,
        }
    }
}

// ── cadence: pure decisions ─────────────────────────────────────────────────────────────────────────

/// The failure back-off after `fails` failures in a row: 15 min, 30, 1 h, 2 h, 4 h, then 6 h.
pub fn backoff_ms(fails: u32) -> i64 {
    let doublings = fails.saturating_sub(1).min(5);
    BACKOFF_FIRST_MS
        .saturating_mul(1_i64 << doublings)
        .min(BACKOFF_MAX_MS)
}

/// The wait after an `error`: [`backoff_ms`], at most [`NO_DATA_BACKOFF_MAX_MS`] when the tool had no numbers.
pub fn error_backoff_ms(st: &ProviderState) -> i64 {
    let max = if st.why == Some(Why::NoData) {
        NO_DATA_BACKOFF_MAX_MS
    } else {
        BACKOFF_MAX_MS
    };
    backoff_ms(st.fails).min(max)
}

/// The next blob's `gen`: now, but always after the last one (a clock that stepped back must not make the
/// phone take a new reading for an old one).
pub fn next_gen(last: Option<i64>, now: i64) -> i64 {
    last.map_or(now, |g| now.max(g.saturating_add(1)))
}

/// The earliest a provider may be read again: [`MIN_READ_GAP_MS`] after its last read (a clock that stepped
/// back behind it counts that read as now).
fn earliest_read_at(st: &ProviderState, now: i64) -> i64 {
    st.checked.map_or(now, |c| c.min(now) + MIN_READ_GAP_MS)
}

/// The earliest bucket reset after `after` (epoch ms), when any reset time parses.
fn earliest_reset_after(groups: &[Group], after: i64) -> Option<i64> {
    groups
        .iter()
        .flat_map(|g| &g.buckets)
        .filter_map(|b| b.resets.as_deref()?.parse::<jiff::Timestamp>().ok())
        .map(jiff::Timestamp::as_millisecond)
        .filter(|ms| *ms > after)
        .min()
}

/// When the next read of a provider is due (epoch ms; `<= now` = now). `used_at`: when it was last used.
/// A clock that stepped back behind the last read counts that read as now.
pub fn next_read_at(st: &ProviderState, used_at: Option<i64>, now: i64) -> i64 {
    let (Some(checked), Some(state)) = (st.checked.map(|c| c.min(now)), st.state) else {
        return now;
    };
    let due = match state {
        ReadState::NotInstalled | ReadState::TooOld => checked + ABSENT_EVERY_MS,
        ReadState::Error => checked + error_backoff_ms(st),
        ReadState::SignedOut => checked + backoff_ms(st.fails).min(SIGNED_OUT_BACKOFF_MAX_MS),
        ReadState::Ok => {
            let used = used_at.is_some_and(|u| now - u <= USED_WINDOW_MS);
            let next = checked + if used { ACTIVE_EVERY_MS } else { IDLE_EVERY_MS };
            earliest_reset_after(&st.groups, checked).map_or(next, |r| next.min(r + RESET_GRACE_MS))
        }
    };
    due.max(earliest_read_at(st, now))
}

/// Whether the provider's CLI was launched after the read at `checked` (signing in means launching it), so
/// a signed-out read is worth repeating before its back-off. A launch time in the future is ignored (it
/// would read every [`MIN_READ_GAP_MS`] until the clock caught up).
pub fn cli_launched_since(launched: Option<i64>, checked: Option<i64>, now: i64) -> bool {
    matches!((launched, checked), (Some(l), Some(c)) if l > c && l <= now)
}

/// Whether a reading with `hash` goes up now: forced (the phone's refresh), a new pairing, a changed
/// reading, or the heartbeat (also when the clock stepped back behind the last upload).
pub fn upload_due(u: &UploadState, hash: &str, pairing: &str, now: i64, forced: bool) -> bool {
    forced
        || u.pairing.as_deref() != Some(pairing)
        || u.hash.as_deref() != Some(hash)
        || u.at.is_none_or(|at| now < at || now - at >= HEARTBEAT_MS)
}

/// Whether the opted-out (empty) blob should go up now: not up yet, and the last attempt (if any) was at
/// least [`ACTIVE_EVERY_MS`] ago.
pub fn off_upload_due(u: &UploadState, now: i64) -> bool {
    !u.off
        && u.tried
            .is_none_or(|t| now < t || now - t >= ACTIVE_EVERY_MS)
}

/// When the reading already held must go up without a new read (epoch ms; `None`: nothing owed). Owed
/// while it has not reached `pairing` (a new or changed pairing) or the last attempt failed. A failure for
/// this same pairing is retried [`ACTIVE_EVERY_MS`] after it (an attempt in the future, a clock that stepped
/// back, is owed now, as in [`off_upload_due`]); a pairing not yet tried is owed at once. Reads keep their own cadence and [`MIN_READ_GAP_MS`].
pub fn upload_owed_at(u: &UploadState, pairing: &str, now: i64) -> Option<i64> {
    let failed = u.tried.is_some() && !u.status.is_some_and(|s| (200..=299).contains(&s));
    if !failed && u.pairing.as_deref() == Some(pairing) {
        return None;
    }
    Some(match u.tried {
        Some(t) if failed && t <= now && u.tried_pairing.as_deref() == Some(pairing) => {
            t + ACTIVE_EVERY_MS
        }
        _ => now,
    })
}

// ── the loop ────────────────────────────────────────────────────────────────────────────────────────

/// Everything the collector task owns.
#[derive(Debug)]
pub struct Collector {
    paths: StatePaths,
    seams: Seams,
    relay: RelayClient,
    trace: TraceFile,
    state: UsageState,
}

/// What one pass decided, for its trace line.
#[derive(Serialize)]
struct ReadLine<'a> {
    event: &'static str,
    provider: &'static str,
    state: ReadState,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<Why>,
    ms: i64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    forced: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    upload: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
}

/// An upload with no read in the same pass (an owed reading: re-paired, or a retry after a failure).
#[derive(Serialize)]
struct UploadLine {
    event: &'static str,
    upload: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
}

/// Something the child did that the trace should know (`sandbox::Note`).
#[derive(Serialize)]
struct NoteLine {
    event: &'static str,
    provider: &'static str,
    note: sandbox::Note,
}

impl Collector {
    pub fn new(paths: StatePaths, seams: Seams, relay: RelayClient) -> Self {
        let state = UsageState::load(&paths.usage_state());
        let trace = TraceFile::new(paths.session_trace());
        Collector {
            paths,
            seams,
            relay,
            trace,
            state,
        }
    }

    fn now(&self) -> i64 {
        self.seams.clock.now().0
    }

    /// The loop: sleep until something is due (at most [`WAKE_MAX_MS`], scaled by `NOMO_TIME_SCALE`) or the
    /// phone asks for a fresh read, then one pass. `recheck` only cuts the sleep short so the wait is worked
    /// out again (the pairing appeared or changed: an unpaired collector sleeps the whole [`WAKE_MAX_MS`]);
    /// it forces nothing, so [`MIN_READ_GAP_MS`] and every cadence still hold. Ends when the helper drops the
    /// senders, or when it aborts the task (a read in flight is killed with its process group,
    /// `sandbox::GroupKill`).
    pub async fn run(mut self, mut refresh: mpsc::Receiver<()>, mut recheck: mpsc::Receiver<()>) {
        loop {
            let wait = self.wait_ms();
            let forced = if wait > 0 {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    clippy::cast_precision_loss,
                    reason = "a scaled wait is a positive whole number of ms, at most 15 minutes"
                )]
                let ms = scaled(wait as f64, self.seams.time_scale) as u64;
                tokio::select! {
                    () = tokio::time::sleep(std::time::Duration::from_millis(ms)) => continue,
                    msg = refresh.recv() => match msg {
                        Some(()) => true,
                        None => return,
                    },
                    msg = recheck.recv() => match msg {
                        Some(()) => continue,
                        None => return,
                    },
                }
            } else {
                // Due now; a refresh that arrived meanwhile is served by this pass.
                refresh.try_recv().is_ok()
            };
            self.pass(forced).await;
        }
    }

    /// How long until the next pass (0 = now), at most [`WAKE_MAX_MS`].
    fn wait_ms(&self) -> i64 {
        let now = self.now();
        let Some(config) = load_config(&self.paths) else {
            return WAKE_MAX_MS;
        };
        if flag_exists(&self.paths.no_usage()) {
            return if off_upload_due(&self.state.upload, now) {
                0
            } else {
                WAKE_MAX_MS
            };
        }
        let home = home_text(&process_env);
        Provider::ALL
            .iter()
            .map(|p| self.read_due_at(*p, &home, now))
            .chain(self.upload_owed_at(config.pairing_id.as_str(), now))
            .min()
            .map_or(WAKE_MAX_MS, |due| (due - now).clamp(0, WAKE_MAX_MS))
    }

    /// [`upload_owed_at`] when there is a reading to send (a provider with an entry); `None` otherwise, so a
    /// computer with nothing to report is never woken for it.
    fn upload_owed_at(&self, pairing: &str, now: i64) -> Option<i64> {
        let has_reading = Provider::ALL
            .iter()
            .any(|p| blob::Entry::of(*p, self.state.provider(*p)).is_some());
        has_reading
            .then(|| upload_owed_at(&self.state.upload, pairing, now))
            .flatten()
    }

    /// When `p` is due: its cadence, or as soon as [`MIN_READ_GAP_MS`] allows when a missing or too-old
    /// tool's binary changed (installed, updated, removed) since the last read. Other states keep their
    /// cadence: the read itself re-checks the version of a changed binary.
    fn read_due_at(&self, p: Provider, home: &str, now: i64) -> i64 {
        let st = self.state.provider(p);
        let absent = matches!(st.state, Some(ReadState::NotInstalled | ReadState::TooOld));
        if absent && p.binary(&process_env) != st.cache.bin {
            return earliest_read_at(st, now);
        }
        if st.state == Some(ReadState::SignedOut)
            && cli_launched_since(p.cli_launched_at(home), st.checked, now)
        {
            return earliest_read_at(st, now);
        }
        next_read_at(st, p.last_used(&self.paths, home), now)
    }

    /// One pass: read every due provider (all when `forced`), upload when due, save. Unpaired: nothing.
    ///
    /// A slow or hung tool holds back nobody else's reading: each is saved as soon as it is read, and on the
    /// phone's refresh, where somebody is waiting, uploaded too. A scheduled pass has one upload, at its end.
    async fn pass(&mut self, forced: bool) {
        let Some(config) = load_config(&self.paths) else {
            return;
        };
        if flag_exists(&self.paths.no_usage()) {
            self.send_off(&config).await;
            return;
        }
        let home = home_text(&process_env);
        let tmp = self.paths.usage_tmp();
        let mut lines = Vec::new();
        for p in Provider::ALL {
            let now = self.now();
            if !forced && self.read_due_at(p, &home, now) > now {
                continue;
            }
            let started = std::time::Instant::now();
            let (trace, clock) = (&self.trace, &self.seams.clock);
            let note = |note: sandbox::Note| {
                trace.write(
                    clock.now(),
                    &NoteLine {
                        event: "usage-child",
                        provider: p.id(),
                        note,
                    },
                );
            };
            let st = self.state.provider_mut(p);
            let read = p.read(&mut st.cache, &tmp, &process_env, &note).await;
            let took = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
            let (state, why) = (read.state, read.why);
            let now = self.now();
            self.state.provider_mut(p).apply(read, now);
            // Best effort, here and below: a failed save only means the next start reads once more.
            let _ = self.state.save(&self.paths.usage_state());
            let (upload, status) = if forced {
                // A tool that is not there has nothing new to say: it asks for no upload of its own.
                let new = state != ReadState::NotInstalled;
                self.send_reading(&config, new).await
            } else {
                (None, None)
            };
            lines.push(ReadLine {
                event: "usage-read",
                provider: p.id(),
                state,
                why,
                ms: took,
                forced,
                upload,
                status,
            });
        }
        let _ = std::fs::remove_dir_all(&tmp);
        if !forced {
            self.send_scheduled(&config, &mut lines).await;
        }
        let _ = self.state.save(&self.paths.usage_state());
        for line in lines {
            self.trace.write(self.seams.clock.now(), &line);
        }
    }

    /// A scheduled pass's one upload, when due, noted in the lines of its reads (or in one of its own).
    async fn send_scheduled(&mut self, config: &Config, lines: &mut [ReadLine<'_>]) {
        // A reading the current pairing has not got (re-paired, or the last upload failed) goes up even
        // when nothing was read: the cached one, never a read out of cadence.
        let now = self.now();
        let owed = self
            .upload_owed_at(config.pairing_id.as_str(), now)
            .is_some_and(|at| at <= now);
        let (upload, status) = self.send_reading(config, owed).await;
        // Only an attempt is worth a line ("unchanged" did nothing): sent, failed, or the blob not built.
        if lines.is_empty()
            && let Some(upload) = upload.filter(|u| *u != "unchanged")
        {
            self.trace.write(
                self.seams.clock.now(),
                &UploadLine {
                    event: "usage-upload",
                    upload,
                    status,
                },
            );
        }
        for line in lines {
            line.upload = upload;
            line.status = status;
        }
    }

    /// Upload the current reading when due. Returns what happened, for the trace.
    async fn send_reading(
        &mut self,
        config: &Config,
        forced: bool,
    ) -> (Option<&'static str>, Option<u16>) {
        let now = self.now();
        let entries: Vec<blob::Entry<'_>> = Provider::ALL
            .iter()
            .filter_map(|p| blob::Entry::of(*p, self.state.provider(*p)))
            .collect();
        let pairing = config.pairing_id.as_str();
        // Nothing to report (no tool installed): an empty list goes only to a pairing that was told
        // something before (the tool was removed), and only once. Otherwise there is nothing to send.
        if entries.is_empty() && self.state.upload.pairing.as_deref() != Some(pairing) {
            return (None, None);
        }
        let mid = crate::activity::upload::load_machine_id(&self.paths.machine_id());
        let machine = crate::hook::machine(&self.seams, config.machine_name.as_deref());
        let generated = next_gen(self.state.upload.generated, now);
        let Some(built) = blob::build(generated, mid.as_deref(), &machine, &entries) else {
            // An attempt with no answer: an owed upload waits out the retry gap instead of spinning.
            let u = &mut self.state.upload;
            u.tried = Some(now);
            u.status = None;
            u.tried_pairing = Some(pairing.to_owned());
            return (Some("build-failed"), None);
        };
        let told = self.state.upload.hash.as_deref() == Some(built.hash.as_str());
        if (entries.is_empty() && told)
            || !upload_due(&self.state.upload, &built.hash, pairing, now, forced)
        {
            return (Some("unchanged"), None);
        }
        let status = blob::upload(&self.relay, config, &built.text).await;
        let u = &mut self.state.upload;
        u.tried = Some(now);
        u.status = status;
        u.tried_pairing = Some(pairing.to_owned());
        u.generated = Some(generated);
        if status.is_some_and(|s| (200..=299).contains(&s)) {
            u.at = Some(now);
            u.hash = Some(built.hash);
            u.pairing = Some(pairing.to_owned());
            u.off = false;
            (Some("sent"), status)
        } else {
            (Some("failed"), status)
        }
    }

    /// The opted-out blob (`providers: []`), once, so the phone drops this computer as a source.
    async fn send_off(&mut self, config: &Config) {
        let now = self.now();
        if !off_upload_due(&self.state.upload, now) {
            return;
        }
        let mid = crate::activity::upload::load_machine_id(&self.paths.machine_id());
        let machine = crate::hook::machine(&self.seams, config.machine_name.as_deref());
        let generated = next_gen(self.state.upload.generated, now);
        let Some(built) = blob::build(generated, mid.as_deref(), &machine, &[]) else {
            // An attempt with no answer, as `send_reading`'s: the retry gap holds instead of a spin.
            let u = &mut self.state.upload;
            u.tried = Some(now);
            u.status = None;
            u.tried_pairing = Some(config.pairing_id.as_str().to_owned());
            let _ = self.state.save(&self.paths.usage_state());
            return;
        };
        let status = blob::upload(&self.relay, config, &built.text).await;
        let u = &mut self.state.upload;
        u.tried = Some(now);
        u.status = status;
        u.tried_pairing = Some(config.pairing_id.as_str().to_owned());
        u.generated = Some(generated);
        if status.is_some_and(|s| (200..=299).contains(&s)) {
            u.off = true;
            u.at = Some(now);
            u.hash = Some(built.hash);
            u.pairing = Some(config.pairing_id.as_str().to_owned());
        }
        let _ = self.state.save(&self.paths.usage_state());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    const NOW: i64 = 1_765_100_000_000;

    fn read_at(state: ReadState, checked: i64, fails: u32) -> ProviderState {
        ProviderState {
            checked: Some(checked),
            state: Some(state),
            fails,
            ..ProviderState::default()
        }
    }

    #[test]
    fn never_read_is_due_now() {
        assert_eq!(next_read_at(&ProviderState::default(), None, NOW), NOW);
    }

    #[test]
    fn used_recently_reads_every_15_minutes_idle_every_3_hours() {
        let st = read_at(ReadState::Ok, NOW - 5 * MINUTE_MS, 0);
        let used = Some(NOW - 30 * MINUTE_MS);
        assert_eq!(next_read_at(&st, used, NOW), NOW + 10 * MINUTE_MS);
        let long_ago = Some(NOW - 3 * HOUR_MS);
        assert_eq!(
            next_read_at(&st, long_ago, NOW),
            NOW - 5 * MINUTE_MS + 3 * HOUR_MS
        );
        assert_eq!(
            next_read_at(&st, None, NOW),
            NOW - 5 * MINUTE_MS + 3 * HOUR_MS
        );
        // Used again while idle: the 15-minute rule applies from the last read, so due at once.
        let idle = read_at(ReadState::Ok, NOW - HOUR_MS, 0);
        assert!(next_read_at(&idle, Some(NOW), NOW) <= NOW);
    }

    #[test]
    fn a_reset_passing_brings_the_next_read_forward_once() {
        let mut st = read_at(ReadState::Ok, NOW, 0);
        st.groups = vec![Group {
            name: "g".to_owned(),
            buckets: vec![
                Bucket {
                    id: "gemini-5h".to_owned(),
                    window: None,
                    left: Some(0.0),
                    resets: Some("2025-12-07T10:30:00Z".to_owned()),
                    name: None,
                },
                Bucket {
                    id: "bad".to_owned(),
                    window: None,
                    left: None,
                    resets: Some("not a time".to_owned()),
                    name: None,
                },
            ],
        }];
        let reset = "2025-12-07T10:30:00Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_millisecond();
        let checked = reset - HOUR_MS;
        st.checked = Some(checked);
        assert_eq!(next_read_at(&st, None, checked), reset + RESET_GRACE_MS);
        // A reset just after a read waits out the minimum gap.
        st.checked = Some(reset - MINUTE_MS);
        assert_eq!(
            next_read_at(&st, None, reset - MINUTE_MS),
            reset - MINUTE_MS + MIN_READ_GAP_MS
        );
        // Once read after the reset, that reset no longer pulls anything forward.
        st.checked = Some(reset + RESET_GRACE_MS);
        assert_eq!(
            next_read_at(&st, None, reset + RESET_GRACE_MS),
            reset + RESET_GRACE_MS + IDLE_EVERY_MS
        );
    }

    /// Signed out, only a CLI launch after the read (signing in launches it) brings the read forward, and a
    /// launch time in the future never does.
    #[test]
    fn a_cli_launch_after_a_signed_out_read_is_a_sign_in_hint() {
        let checked = Some(NOW);
        assert!(cli_launched_since(
            Some(NOW + MINUTE_MS),
            checked,
            NOW + 2 * MINUTE_MS
        ));
        assert!(
            !cli_launched_since(Some(NOW), checked, NOW + MINUTE_MS),
            "the read's own launch"
        );
        assert!(!cli_launched_since(Some(NOW - 1), checked, NOW + MINUTE_MS));
        assert!(
            !cli_launched_since(None, checked, NOW + MINUTE_MS),
            "never launched"
        );
        assert!(
            !cli_launched_since(Some(NOW + MINUTE_MS), None, NOW + MINUTE_MS),
            "never read"
        );
        assert!(
            !cli_launched_since(Some(NOW + HOUR_MS), checked, NOW + MINUTE_MS),
            "a future mtime"
        );
        // When it holds, the read is due as soon as the minimum gap allows.
        let st = read_at(ReadState::SignedOut, NOW, 8);
        assert_eq!(
            earliest_read_at(&st, NOW + MINUTE_MS),
            NOW + MIN_READ_GAP_MS
        );
    }

    #[test]
    fn failures_back_off_to_six_hours_and_a_success_resets() {
        let waits: Vec<i64> = (1..=8).map(backoff_ms).collect();
        assert_eq!(
            waits,
            [15, 30, 60, 120, 240, 360, 360, 360].map(|m| m * MINUTE_MS)
        );
        assert_eq!(backoff_ms(u32::MAX), BACKOFF_MAX_MS);
        let st = read_at(ReadState::Error, NOW, 3);
        assert_eq!(
            next_read_at(&st, Some(NOW), NOW),
            NOW + HOUR_MS,
            "used or not"
        );
        let st = read_at(ReadState::SignedOut, NOW, 1);
        assert_eq!(next_read_at(&st, None, NOW), NOW + 15 * MINUTE_MS);
        // Signed out stops at 1 h, so signing back in shows within the hour; other errors go on to 6 h.
        let st = read_at(ReadState::SignedOut, NOW, 8);
        assert_eq!(next_read_at(&st, None, NOW), NOW + HOUR_MS);
        assert_eq!(
            next_read_at(&st, Some(NOW + 10 * MINUTE_MS), NOW + 20 * MINUTE_MS),
            NOW + HOUR_MS,
            "IDE or app use does not shorten it"
        );
        let st = read_at(ReadState::Error, NOW, 8);
        assert_eq!(next_read_at(&st, None, NOW), NOW + 6 * HOUR_MS);

        let mut st = ProviderState::default();
        st.apply(Read::ok(Vec::new()), NOW);
        st.apply(
            Read::failed(ReadState::Error, Some(Why::Timeout), None),
            NOW,
        );
        st.apply(
            Read::failed(ReadState::Error, Some(Why::Timeout), None),
            NOW,
        );
        assert_eq!(st.fails, 2);
        assert_eq!(st.at, Some(NOW), "an error keeps the last good numbers");
        st.apply(Read::ok(Vec::new()), NOW + 1);
        assert_eq!((st.fails, st.why), (0, None));
    }

    /// A tool with no numbers yet is asked at least hourly: they come with the next use.
    #[test]
    fn no_data_backs_off_to_an_hour_only() {
        let st = |why| ProviderState {
            why: Some(why),
            ..read_at(ReadState::Error, NOW, 9)
        };
        assert_eq!(
            next_read_at(&st(Why::NoData), None, NOW),
            NOW + NO_DATA_BACKOFF_MAX_MS
        );
        assert_eq!(
            next_read_at(&st(Why::NoAllowance), None, NOW),
            NOW + BACKOFF_MAX_MS
        );
    }

    #[test]
    fn a_missing_or_old_tool_is_checked_daily() {
        for state in [ReadState::NotInstalled, ReadState::TooOld] {
            let st = read_at(state, NOW, 0);
            assert_eq!(next_read_at(&st, Some(NOW), NOW), NOW + ABSENT_EVERY_MS);
        }
        let mut st = ProviderState::default();
        st.apply(Read::ok(Vec::new()), NOW);
        st.apply(Read::failed(ReadState::NotInstalled, None, None), NOW);
        assert_eq!((st.at, st.ver.as_deref()), (None, None));
    }

    #[test]
    fn gen_only_goes_up_even_when_the_clock_steps_back() {
        assert_eq!(next_gen(None, NOW), NOW);
        assert_eq!(next_gen(Some(NOW - HOUR_MS), NOW), NOW);
        assert_eq!(next_gen(Some(NOW + HOUR_MS), NOW), NOW + HOUR_MS + 1);
        assert_eq!(next_gen(Some(NOW), NOW), NOW + 1);
    }

    #[test]
    fn a_clock_step_back_does_not_park_the_reader() {
        let st = read_at(ReadState::Ok, NOW + 10 * HOUR_MS, 0);
        assert_eq!(next_read_at(&st, Some(NOW), NOW), NOW + ACTIVE_EVERY_MS);
    }

    #[test]
    fn uploads_go_on_change_heartbeat_pairing_or_refresh() {
        let u = UploadState {
            at: Some(NOW - HOUR_MS),
            hash: Some("h".to_owned()),
            pairing: Some("p".to_owned()),
            ..UploadState::default()
        };
        assert!(
            !upload_due(&u, "h", "p", NOW, false),
            "unchanged, inside the heartbeat"
        );
        assert!(upload_due(&u, "h2", "p", NOW, false), "changed");
        assert!(upload_due(&u, "h", "p2", NOW, false), "new pairing");
        assert!(upload_due(&u, "h", "p", NOW, true), "refresh");
        assert!(
            upload_due(&u, "h", "p", NOW - HOUR_MS + HEARTBEAT_MS, false),
            "heartbeat"
        );
        assert!(
            upload_due(&u, "h", "p", NOW - 2 * HOUR_MS, false),
            "clock stepped back"
        );
        assert!(
            upload_due(&UploadState::default(), "h", "p", NOW, false),
            "never sent"
        );
    }

    /// PC test (9 Dec): a reading accepted by pairing A was never sent to the new pairing B, and a failed
    /// upload waited for the next read (up to 3 h). Both are owed without a read.
    #[test]
    fn a_new_pairing_or_a_failed_upload_is_owed_without_a_read() {
        let sent = UploadState {
            at: Some(NOW),
            hash: Some("h".to_owned()),
            pairing: Some("a".to_owned()),
            tried: Some(NOW),
            status: Some(200),
            tried_pairing: Some("a".to_owned()),
            ..UploadState::default()
        };
        assert_eq!(upload_owed_at(&sent, "a", NOW), None, "up to date");
        assert_eq!(upload_owed_at(&sent, "b", NOW), Some(NOW), "re-paired");
        assert_eq!(
            upload_owed_at(&UploadState::default(), "a", NOW),
            Some(NOW),
            "never sent"
        );

        // Failed for this pairing: retried after the gap, not before; a pairing not yet tried goes at once.
        let failed = UploadState {
            tried: Some(NOW),
            status: Some(400),
            ..sent
        };
        assert_eq!(
            upload_owed_at(&failed, "a", NOW),
            Some(NOW + ACTIVE_EVERY_MS)
        );
        let no_answer = UploadState {
            status: None,
            ..failed.clone()
        };
        assert_eq!(
            upload_owed_at(&no_answer, "a", NOW),
            Some(NOW + ACTIVE_EVERY_MS)
        );
        assert_eq!(
            upload_owed_at(&failed, "b", NOW),
            Some(NOW),
            "another pairing"
        );
        // A state from before `triedPairing`: one attempt at once, then the gap.
        let legacy = UploadState {
            tried_pairing: None,
            ..failed.clone()
        };
        assert_eq!(
            upload_owed_at(&legacy, "a", NOW + MINUTE_MS),
            Some(NOW + MINUTE_MS)
        );
        // A clock that stepped back behind the attempt: owed now (one attempt resets `tried`).
        assert_eq!(
            upload_owed_at(&failed, "a", NOW - HOUR_MS),
            Some(NOW - HOUR_MS)
        );
    }

    #[test]
    fn the_off_blob_goes_once_and_retries_slowly() {
        let mut u = UploadState::default();
        assert!(off_upload_due(&u, NOW));
        u.tried = Some(NOW);
        assert!(!off_upload_due(&u, NOW + MINUTE_MS));
        assert!(off_upload_due(&u, NOW + ACTIVE_EVERY_MS));
        u.off = true;
        assert!(!off_upload_due(&u, NOW + HOUR_MS));
    }

    #[cfg(unix)] // Windows: asserts Unix file modes
    #[test]
    fn the_state_file_round_trips_and_a_damaged_one_starts_over() {
        let mut state = UsageState::default();
        state.antigravity.apply(
            Read {
                ver: Some("1.5.22".to_owned()),
                ..Read::ok(vec![Group {
                    name: "G".to_owned(),
                    buckets: vec![Bucket {
                        id: "gemini-weekly".to_owned(),
                        window: Some("weekly".to_owned()),
                        left: Some(0.5),
                        resets: None,
                        name: None,
                    }],
                }])
            },
            NOW,
        );
        state.upload.at = Some(NOW);
        let text = to_js_json(&state).unwrap();
        assert_eq!(UsageState::parse(&text), state);
        assert_eq!(
            UsageState::parse("{\"antigravity\":7}"),
            UsageState::default()
        );
        assert_eq!(UsageState::parse(""), UsageState::default());
        let dir = crate::base::fsx::testdir::TestDir::new("usage-state");
        let path = dir.path().join("usage-state.json");
        state.save(&path).unwrap();
        assert_eq!(UsageState::load(&path), state);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn numbers_read_back_from_disk_are_re_bounded() {
        let long = "x".repeat(500);
        let text = format!(
            r#"{{"antigravity":{{"groups":[{{"name":"{long}","buckets":[{{"id":"{long}","left":7}}]}},{{"name":"empty","buckets":[]}}]}}}}"#
        );
        let state = UsageState::parse(&text);
        let g = state.antigravity.groups.first().unwrap();
        assert_eq!(g.name.len(), STR_MAX);
        assert_eq!(
            g.buckets.first().map(|b| (b.id.len(), b.left)),
            Some((STR_MAX, None))
        );
        assert_eq!(
            state.antigravity.groups.len(),
            1,
            "an empty group is dropped"
        );
    }
}
