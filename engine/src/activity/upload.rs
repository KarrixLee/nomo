//! One activity cycle and its upload: the computer id, the upload gates, load → scan → freeze → upload →
//! save, and the hourly loop's decisions (`loadMachineId`, `maybeUpload`, `runActivityCycle`,
//! `startActivityLoop` in `core/activity.ts`).
//!
//! The loop runs once at start, then hourly. An upload needs changed rows AND ≥ 6 h since the last one,
//! except the first upload to a NEW pairing (a re-pair: the new pairing has no blob yet), which goes out
//! within a minute, and the first changed rows after a plugin update, which skip the 6 h wait once.
//! Unchanged rows are re-sent every 7 days so the relay's 35-day copy never expires. `reset` and the phone's
//! `activity-refresh` force one, and a helper about to stop because it is idle sends changed rows without the
//! wait ([`Gate`]).
//!
//! THE RELAY'S HINT: the answer to an upload may carry `nextUploadSec` ([`upload_every_sec`]). While that is
//! under 6 h, every upload that is due goes out even with unchanged rows, so the payload's `gen` tells the
//! phone how far this computer's numbers reach.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;

use super::Roots;
use super::scan::{Cursor, parse_cursor, scan_all, serialize_cursor};
use super::state::{Payload, State, Zone, push_json_str};
use crate::base::config::Config;
use crate::base::fsx::{MODE_OWNER_ONLY, ReadError, atomic_write, read_limited};
use crate::base::json::{LenientNumber, from_object_text};
use crate::base::jsstr::js_trim;
use crate::base::paths::StatePaths;
use crate::base::version::{PLUGIN_VERSION, PluginVersion};
use crate::wire::relay::{Auth, RelayError, Request, Response, full_text_request};

const HOUR_MS: f64 = 3_600_000.0;
/// The wait between two uploads, in seconds: the usual one, and the shortest the relay may ask for.
pub const UPLOAD_EVERY_SEC: f64 = 6.0 * 3600.0;
const UPLOAD_EVERY_MIN_SEC: f64 = 3600.0;
/// Re-send unchanged rows this often: the relay drops the blob after 35 days.
pub const REFRESH_EVERY_MS: f64 = 7.0 * 24.0 * HOUR_MS;
/// The upload's whole-exchange timeout.
pub const UPLOAD_TIMEOUT: Duration = Duration::from_secs(15);
/// The loop: a full cycle this often, and a re-pair check this often (both scaled by `NOMO_TIME_SCALE`).
pub const KICK_EVERY_MS: f64 = HOUR_MS;
pub const TICK_EVERY_MS: f64 = 60_000.0;
/// D55: a state file this large is not loaded and the cycle does nothing (TypeScript read any size; a
/// real one is a few MB, and starting over would overwrite the history).
const DAYS_FILE_MAX: usize = 1024 * 1024 * 1024;
/// The cursor only saves work: past this it is simply started afresh.
const CURSOR_FILE_MAX: usize = 256 * 1024 * 1024;

// ── the computer id ─────────────────────────────────────────────────────────────────────────────

/// `^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$`.
fn is_v4_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// `mid`: a RANDOM v4 UUID minted once per computer and kept (0600) in the state dir, so the phone can
/// tell two pairings of the same computer apart from two computers. Never derived from hardware, hostname
/// or user; survives re-pairing (unpair leaves it), regenerated when the file is deleted or unreadable.
/// Sealed inside the payload: the relay never sees it. `None` when a new one cannot be written.
pub fn load_machine_id(path: &Path) -> Option<String> {
    let have = read_limited(path, 4096).unwrap_or_default();
    let have = js_trim(&have);
    if is_v4_uuid(have) {
        return Some(have.to_owned());
    }
    let mut b = crate::crypto::random_bytes::<16>().ok()?;
    if let Some(x) = b.get_mut(6) {
        *x = (*x & 0x0f) | 0x40;
    }
    if let Some(x) = b.get_mut(8) {
        *x = (*x & 0x3f) | 0x80;
    }
    let hex = crate::crypto::hex(&b);
    let mid = format!(
        "{}-{}-{}-{}-{}",
        hex.get(0..8)?,
        hex.get(8..12)?,
        hex.get(12..16)?,
        hex.get(16..20)?,
        hex.get(20..32)?
    );
    atomic_write(path, mid.as_bytes(), Some(MODE_OWNER_ONLY)).ok()?;
    Some(mid)
}

// ── the upload ──────────────────────────────────────────────────────────────────────────────────

/// `nextUploadSec` as this computer follows it: 1 to 6 hours; missing or not a number, 6 hours.
pub fn upload_every_sec(asked: Option<f64>) -> f64 {
    asked
        .filter(|s| s.is_finite())
        .map_or(UPLOAD_EVERY_SEC, |s| {
            s.clamp(UPLOAD_EVERY_MIN_SEC, UPLOAD_EVERY_SEC)
        })
}

/// The wait the relay's answer to an upload asks for.
fn next_upload_sec(answer: &str) -> f64 {
    #[derive(Deserialize)]
    struct Answer {
        #[serde(default, rename = "nextUploadSec")]
        next_upload_sec: LenientNumber,
    }
    let mut scratch = None;
    let asked = from_object_text::<Answer>(answer, &mut scratch).and_then(|a| a.next_upload_sec.0);
    upload_every_sec(asked)
}

/// What lets a cycle upload before its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Nothing: the hourly loop.
    Due,
    /// Changed rows go out whatever the wait: the helper is about to stop.
    Changed,
    /// Everything goes out, changed or not: `reset` and the phone's refresh.
    Force,
}

/// How a request reaches the relay: the helper's warm client, `reset`'s blocking one, or a test's fake.
pub type Send<'a> = dyn FnMut(&Request) -> Result<Response, RelayError> + 'a;

/// `maybeUpload`: seal + POST the payload when the gates allow (module notes). Whether it was sent; a
/// failure (non-2xx, network, timeout) leaves the state untouched. Never panics, never errors.
pub fn maybe_upload(
    state: &mut State,
    config: &Config,
    now: f64,
    send: &mut Send<'_>,
    mid: Option<&str>,
    gate: Gate,
) -> bool {
    let forced = gate == Gate::Force || config.pairing_id.as_str() != state.last_pairing;
    let hinted = state.next_upload_sec < UPLOAD_EVERY_SEC;
    let every = state.next_upload_sec * 1000.0;
    // Only the hourly kick asks, and a scan a second quicker than the last one would find a one-hour wait
    // not over and leave it to the next kick, an hour on. So a hinted upload goes with the kick NEAREST its time.
    let wait = if hinted {
        every - KICK_EVERY_MS / 2.0
    } else {
        every
    };
    let since = now - state.last_upload;
    let time_due =
        forced || gate == Gate::Changed || state.last_version != PLUGIN_VERSION || since >= wait;
    if state.is_empty() || !time_due {
        return false;
    }
    let Payload { text, hash } = state.build_payload(now, mid);
    if !forced && !hinted && hash == state.last_hash && since < REFRESH_EVERY_MS {
        return false;
    }
    let Ok(blob) = crate::crypto::blob::seal(&config.e2e_key, text.as_bytes()) else {
        return false;
    };
    let mut body = String::with_capacity(blob.len() + 64);
    body.push_str("{\"v\":2,\"sessionId\":\"activity\",\"what\":\"activity\",\"blob\":");
    push_json_str(&mut body, &blob);
    body.push('}');
    let auth = Auth {
        pairing_id: &config.pairing_id,
        pc_secret: &config.pc_secret,
    };
    let mut request = full_text_request(&config.url, auth, &PluginVersion::current(), body);
    request.timeout = UPLOAD_TIMEOUT;
    let answer = match send(&request) {
        Ok(r) if (200..=299).contains(&r.status) => r,
        _ => return false,
    };
    state.next_upload_sec = next_upload_sec(&answer.body_text());
    state.last_upload = now;
    state.last_hash = hash;
    config
        .pairing_id
        .as_str()
        .clone_into(&mut state.last_pairing);
    PLUGIN_VERSION.clone_into(&mut state.last_version);
    true
}

// ── one cycle ───────────────────────────────────────────────────────────────────────────────────

/// What one cycle did (`ActivityOutcome`, plus `Failed` for what TypeScript threw: the files could not be
/// saved, or the state file was too large to load).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// Nothing to send: no rows.
    Empty,
    /// Gated, or the POST failed.
    NotSent,
    Unpaired,
    Failed,
}

/// Everything a cycle needs from its caller (`CycleDeps`).
pub struct Cycle<'a> {
    /// `None` = unpaired: nothing is read or written.
    pub config: Option<&'a Config>,
    /// Where `activity-days.json`, `activity-cursor.json` and `machine-id` live.
    pub paths: &'a StatePaths,
    /// The scan roots, built only when a scan runs (`defaultRoots`).
    pub roots: &'a dyn Fn() -> Roots,
    /// The zone a state file without one adopts (the computer's).
    pub zone: &'a dyn Fn() -> Zone,
    pub now: &'a dyn Fn() -> f64,
    /// `false`: upload the rows already on disk, no history scan (the re-pair fast path).
    pub scan: bool,
    pub gate: Gate,
    /// Set when the helper is stopping: the scan ends at the next file, what it read is saved, and
    /// nothing is uploaded.
    pub stop: &'a AtomicBool,
}

impl std::fmt::Debug for Cycle<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cycle")
            .field("scan", &self.scan)
            .field("gate", &self.gate)
            .finish_non_exhaustive()
    }
}

/// Days first, then the cursor: a crash between the two leaves the cursor behind, and dedupe absorbs
/// the re-read.
fn save(paths: &StatePaths, state: &State, cursor: &Cursor) -> std::io::Result<()> {
    atomic_write(
        &paths.activity_days(),
        state.serialize().as_bytes(),
        Some(MODE_OWNER_ONLY),
    )?;
    atomic_write(
        &paths.activity_cursor(),
        serialize_cursor(cursor).as_bytes(),
        Some(MODE_OWNER_ONLY),
    )
}

/// `runActivityCycle`: load the state and cursor, scan (unless `scan` is off), freeze, upload when due,
/// save when anything may have changed. Blocking (files, SQLite); the helper runs it off the sweep.
pub fn run_cycle(c: &Cycle<'_>, send: &mut Send<'_>) -> Outcome {
    let Some(config) = c.config else {
        return Outcome::Unpaired;
    };
    let text = match read_limited(&c.paths.activity_days(), DAYS_FILE_MAX) {
        Ok(text) => text,
        Err(ReadError::TooLarge { .. }) => return Outcome::Failed,
        Err(ReadError::Io(_)) => String::new(),
    };
    let mut state = State::parse(&text, (c.zone)());
    drop(text);
    let mut cursor = read_limited(&c.paths.activity_cursor(), CURSOR_FILE_MAX)
        .map_or_else(|_| Cursor::new(), |t| parse_cursor(&t));
    if c.scan {
        // A failed checkpoint is safe to pass over: the next one, or the final save, writes it again.
        let mut checkpoint = |s: &State, cur: &Cursor| {
            let _ = save(c.paths, s, cur);
        };
        scan_all(
            &mut state,
            &mut cursor,
            &(c.roots)(),
            (c.now)(),
            c.stop,
            &mut checkpoint,
        );
        state.freeze((c.now)());
    }
    if c.stop.load(Ordering::Relaxed) {
        return match save(c.paths, &state, &cursor) {
            Ok(()) => Outcome::NotSent,
            Err(_) => Outcome::Failed,
        };
    }
    let mid = load_machine_id(&c.paths.machine_id());
    let uploaded = maybe_upload(&mut state, config, (c.now)(), send, mid.as_deref(), c.gate);
    if (c.scan || uploaded) && save(c.paths, &state, &cursor).is_err() {
        return Outcome::Failed;
    }
    if uploaded {
        Outcome::Sent
    } else if state.is_empty() {
        Outcome::Empty
    } else {
        Outcome::NotSent
    }
}

/// `reset`'s step 4 (M9 calls this): a forced cycle with the real roots, the computer's zone and a
/// blocking upload, as `runActivityCycle({config, force: true})`. `now` is the process clock (the
/// `NOMO_TEST_NOW_MS` seam included).
pub fn run_reset_cycle(paths: &StatePaths, config: &Config, now: &dyn Fn() -> f64) -> Outcome {
    let roots = || Roots::from_env(&crate::base::paths::process_env);
    let never = AtomicBool::new(false);
    let cycle = Cycle {
        config: Some(config),
        paths,
        roots: &roots,
        zone: &Zone::system,
        now,
        scan: true,
        gate: Gate::Force,
        stop: &never,
    };
    run_cycle(&cycle, &mut crate::wire::relay::send_blocking)
}

/// The line `reset` prints for a forced cycle's outcome (none when unpaired).
pub fn reset_line(outcome: Outcome) -> Option<&'static str> {
    match outcome {
        Outcome::Unpaired => None,
        Outcome::Sent => Some("Sent your activity summary (heatmap and streak) to your phone."),
        Outcome::Empty => Some("No activity to send yet."),
        Outcome::NotSent | Outcome::Failed => Some(
            "Could not send your activity summary right now — it will be sent again automatically later.",
        ),
    }
}

// ── the loop ────────────────────────────────────────────────────────────────────────────────────

/// `startActivityLoop`'s decisions. The helper owns the timers: [`LoopState::kick`] at start and every
/// [`KICK_EVERY_MS`], [`LoopState::tick`] every [`TICK_EVERY_MS`] (both scaled by `NOMO_TIME_SCALE`), and
/// [`LoopState::done`] when a cycle it started ends. Overlapping runs are skipped.
#[derive(Debug, Default)]
pub struct LoopState {
    busy: bool,
    /// The pairing the last run saw (`""` = unpaired); `None` until the first run ended.
    seen: Option<String>,
}

impl LoopState {
    /// The hourly kick: whether to run a full cycle (scan on) now.
    pub fn kick(&mut self) -> bool {
        if self.busy {
            return false;
        }
        self.busy = true;
        true
    }

    /// The one-minute tick, given the pairing `config.json` holds now. When the pairing changed since the
    /// last run (a re-pair under a live helper: `pair` does not restart a same-build helper), a cycle runs:
    /// `Some(true)` to scan (the first pairing needs the scan anyway), `Some(false)` to re-send the rows
    /// on disk without one.
    pub fn tick(&mut self, pairing: Option<&str>) -> Option<bool> {
        let seen = self.seen.as_deref().filter(|_| !self.busy)?;
        let pairing = pairing?;
        if pairing == seen {
            return None;
        }
        let scan = seen.is_empty();
        self.busy = true;
        Some(scan)
    }

    /// A cycle ended (whatever its outcome: a failed first pairing waits for the hourly kick, it is not
    /// retried every minute). `pairing` is the one that cycle ran with.
    pub fn done(&mut self, pairing: Option<&str>) {
        self.seen = Some(pairing.unwrap_or("").to_owned());
        self.busy = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loop_skips_overlaps_and_reacts_to_a_re_pair_once() {
        let mut l = LoopState::default();
        assert_eq!(l.tick(Some("a")), None, "nothing before the first run ends");
        assert!(l.kick());
        assert!(!l.kick(), "busy");
        l.done(None);
        assert_eq!(l.tick(None), None, "still unpaired");
        assert_eq!(l.tick(Some("a")), Some(true), "first pairing: scan");
        assert_eq!(l.tick(Some("b")), None, "busy");
        l.done(Some("a"));
        assert_eq!(l.tick(Some("a")), None);
        assert_eq!(l.tick(Some("b")), Some(false), "re-pair: re-send only");
    }

    #[test]
    fn machine_id_is_kept_or_minted() {
        let dir = crate::base::fsx::testdir::TestDir::new("mid");
        let path = dir.path().join("machine-id");
        let first = load_machine_id(&path).unwrap();
        assert!(is_v4_uuid(&first));
        assert_eq!(load_machine_id(&path).as_deref(), Some(first.as_str()));
        std::fs::write(&path, "garbage").unwrap();
        let second = load_machine_id(&path).unwrap();
        assert_ne!(second, first);
        std::fs::write(&path, format!("  {second}\n")).unwrap();
        assert_eq!(load_machine_id(&path), Some(second));
    }

    const T0: f64 = 1_728_000_000_000.0;
    const MIN: f64 = 60_000.0;

    fn config(pairing: &str) -> Config {
        Config {
            url: "http://127.0.0.1:9".to_owned(),
            pairing_id: crate::base::config::PairingId::parse(pairing).unwrap(),
            pc_secret: crate::base::config::PcSecret::new("secret"),
            e2e_key: crate::crypto::SymmetricKey::from_slice(&[7; 32]).unwrap(),
            machine_name: None,
        }
    }

    fn a_turn(id: &str) -> crate::activity::Event<'static> {
        crate::activity::Event {
            ts: T0,
            timing: crate::activity::Timing::Own,
            agent: crate::activity::Agent::Claude,
            session_id: std::borrow::Cow::Borrowed("s"),
            kind: crate::activity::Kind::Turn,
            id: id.to_owned(),
            model: None,
            tokens: None,
        }
    }

    /// One relay that answers every upload with 200 and `answer`.
    fn upload(state: &mut State, config: &Config, now: f64, gate: Gate, answer: &str) -> bool {
        let mut send = |_: &Request| {
            Ok(Response {
                status: 200,
                body: answer.as_bytes().to_vec(),
            })
        };
        maybe_upload(state, config, now, &mut send, None, gate)
    }

    #[test]
    fn the_wait_the_relay_asks_for_is_one_to_six_hours() {
        for (answer, want) in [
            (r#"{"ok":true,"nextUploadSec":7200}"#, 7200.0),
            (r#"{"nextUploadSec":3600}"#, 3600.0),
            (r#"{"nextUploadSec":1}"#, 3600.0),
            (r#"{"nextUploadSec":-5}"#, 3600.0),
            (r#"{"nextUploadSec":1e300}"#, UPLOAD_EVERY_SEC),
            (r#"{"nextUploadSec":"3600"}"#, UPLOAD_EVERY_SEC),
            (r#"{"nextUploadSec":null}"#, UPLOAD_EVERY_SEC),
            (r#"{"ok":true}"#, UPLOAD_EVERY_SEC),
            ("[3600]", UPLOAD_EVERY_SEC),
            ("", UPLOAD_EVERY_SEC),
            ("not json", UPLOAD_EVERY_SEC),
        ] {
            assert_eq!(next_upload_sec(answer), want, "{answer}");
        }
    }

    #[test]
    fn a_hinted_wait_uploads_unchanged_rows_every_hour_and_never_every_other() {
        let config = config("0123456789abcdef0123456789abcdef");
        let mut st = State::empty(crate::activity::state::Zone::named("UTC").unwrap());
        st.add_event(&a_turn("a"));
        let hourly = r#"{"nextUploadSec":3600}"#;
        assert!(
            upload(&mut st, &config, T0, Gate::Due, hourly),
            "a new pairing"
        );
        // The kick's scan was two seconds quicker than the last one: this is still its hour.
        let mut at = T0 + 60.0 * MIN - 2000.0;
        assert!(upload(&mut st, &config, at, Gate::Due, hourly));
        assert!(!upload(
            &mut st,
            &config,
            at + 20.0 * MIN,
            Gate::Due,
            hourly
        ));
        at += 60.0 * MIN;
        assert!(
            upload(&mut st, &config, at, Gate::Due, "{}"),
            "the last hinted one"
        );
        // No hint any more: six hours, and only what changed.
        assert!(!upload(&mut st, &config, at + 60.0 * MIN, Gate::Due, "{}"));
        assert!(!upload(&mut st, &config, at + 361.0 * MIN, Gate::Due, "{}"));
        st.add_event(&a_turn("b"));
        assert!(!upload(&mut st, &config, at + 359.0 * MIN, Gate::Due, "{}"));
        assert!(upload(&mut st, &config, at + 361.0 * MIN, Gate::Due, "{}"));
    }

    #[test]
    fn a_stopping_helper_sends_what_changed_and_a_refresh_sends_everything() {
        let config = config("0123456789abcdef0123456789abcdef");
        let mut st = State::empty(crate::activity::state::Zone::named("UTC").unwrap());
        assert!(!upload(&mut st, &config, T0, Gate::Force, "{}"), "no rows");
        st.add_event(&a_turn("a"));
        assert!(upload(&mut st, &config, T0, Gate::Changed, "{}"));
        assert!(!upload(&mut st, &config, T0 + MIN, Gate::Changed, "{}"));
        assert!(upload(&mut st, &config, T0 + MIN, Gate::Force, "{}"));
        st.add_event(&a_turn("b"));
        assert!(!upload(&mut st, &config, T0 + 2.0 * MIN, Gate::Due, "{}"));
        assert!(upload(
            &mut st,
            &config,
            T0 + 2.0 * MIN,
            Gate::Changed,
            "{}"
        ));
        // A refusal changes nothing: the next cycle tries again.
        st.add_event(&a_turn("c"));
        let before = st.serialize();
        let mut refuse = |_: &Request| {
            Ok(Response {
                status: 429,
                body: br#"{"nextUploadSec":3600}"#.to_vec(),
            })
        };
        let at = T0 + 3.0 * MIN;
        assert!(!maybe_upload(
            &mut st,
            &config,
            at,
            &mut refuse,
            None,
            Gate::Force
        ));
        assert_eq!(st.serialize(), before);
    }
}
