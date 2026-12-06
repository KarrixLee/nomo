//! One activity cycle and its upload: the computer id, the upload gates, load → scan → freeze → upload →
//! save, and the hourly loop's decisions (`loadMachineId`, `maybeUpload`, `runActivityCycle`,
//! `startActivityLoop` in `core/activity.ts`).
//!
//! The loop runs once at start, then hourly. An upload needs changed rows AND ≥ 6 h since the last one,
//! except the first upload to a NEW pairing (a re-pair: the new pairing has no blob yet), which goes out
//! within a minute, and the first changed rows after a plugin update, which skip the 6 h wait once.
//! Unchanged rows are re-sent every 7 days so the relay's 35-day copy never expires. `reset` forces one.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::Roots;
use super::scan::{Cursor, parse_cursor, scan_all, serialize_cursor};
use super::state::{Payload, State, Zone, push_json_str};
use crate::base::config::Config;
use crate::base::fsx::{MODE_OWNER_ONLY, ReadError, atomic_write, read_limited};
use crate::base::jsstr::js_trim;
use crate::base::paths::StatePaths;
use crate::base::version::{PLUGIN_VERSION, PluginVersion};
use crate::wire::relay::{Auth, RelayError, Request, Response, full_text_request};

const HOUR_MS: f64 = 3_600_000.0;
pub const UPLOAD_EVERY_MS: f64 = 6.0 * HOUR_MS;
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
    force: bool,
) -> bool {
    let due = force || config.pairing_id.as_str() != state.last_pairing;
    let time_due =
        due || state.last_version != PLUGIN_VERSION || now - state.last_upload >= UPLOAD_EVERY_MS;
    if state.is_empty() || !time_due {
        return false;
    }
    let Payload { text, hash } = state.build_payload(now, mid);
    if !due && hash == state.last_hash && now - state.last_upload < REFRESH_EVERY_MS {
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
    match send(&request) {
        Ok(r) if (200..=299).contains(&r.status) => {}
        _ => return false,
    }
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
    /// Upload even inside the 6 h gate or with unchanged rows (`reset` only).
    pub force: bool,
    /// Set when the helper is stopping: the scan ends at the next file, what it read is saved, and
    /// nothing is uploaded.
    pub stop: &'a AtomicBool,
}

impl std::fmt::Debug for Cycle<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cycle")
            .field("scan", &self.scan)
            .field("force", &self.force)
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
    let uploaded = maybe_upload(&mut state, config, (c.now)(), send, mid.as_deref(), c.force);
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
        force: true,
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

    #[cfg(unix)] // Windows: an owner-checked state file, not built yet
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
}
