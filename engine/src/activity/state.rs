//! The day rows (`activity-days.json`): folding an event in, freezing old days, the file's exact text,
//! and the upload payload (`addEvent`, `grow`, `freeze`, `parseState`, `serializeState`, `buildPayload`,
//! `payloadHash` in `core/activity.ts`).
//!
//! IDEMPOTENCE: every event has a stable id. A HOT row (day within [`HOT_DAYS`]) keeps the short hashes of
//! the ids and session ids it counted, so re-reading a line (a shrunk or replaced file, a crashed run, CC
//! copying history into a resumed transcript) never counts twice. Older rows are FROZEN (hashes dropped)
//! and accept no more events; a day with no row yet is accepted, then frozen at the end of the run.
//!
//! DAYS: bucketed in the zone pinned in the state on its first scan (`tz`), not the computer's current
//! zone, so travelling never moves an hour of tokens to another day.
//!
//! QUARTER HOURS (`q`): a hot row also keeps its tokens per UTC quarter hour and model, beside `u` and never
//! used to compute it, so the phone can add up any range that starts and ends on a quarter hour. An event
//! whose time is only guessed ([`Timing::Guessed`]) gets none; its row's `q` then does not add up to its `u`,
//! which is how the phone knows the row is incomplete. `q` is dropped when the row freezes. Older engines
//! ignore the key (and drop it when they write the file).
//!
//! MEMORY: a dedupe hash (`h12`, the first 12 base64 characters of a SHA-1) is exactly 9 bytes, kept as
//! bytes in an insertion-ordered set; the file is deserialized straight into these types, never into a
//! JSON tree. The state is bounded by [`State::freeze`]: at most [`MAX_DAYS`] of rows, hash sets only on
//! the last [`HOT_DAYS`]. `q` holds at most one entry per quarter hour of the day and model.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::ops::Range;

use indexmap::{IndexMap, IndexSet};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde_json::value::RawValue;
use sha1::{Digest, Sha1};

use super::js::{JsObj, JsPrim};
use super::upload::{UPLOAD_EVERY_SEC, upload_every_sec};
use super::{Agent, Event, Kind, Timing, Tokens};
use crate::base::json::{LenientNumber, LenientStr, array_index, from_object_text, js_number_text};
use crate::base::jsstr::{js_exact_integer, js_to_number, utf16_len};

/// Days a row keeps its dedupe hashes: longer than Claude Code's 30-day transcript retention.
pub const HOT_DAYS: f64 = 40.0;
/// Rows older than this are deleted.
pub const MAX_DAYS: f64 = 400.0;
pub const DAY_MS: f64 = 86_400_000.0;
/// The relay refuses blobs over 1.4 M base64 characters; the oldest days are dropped past this.
pub const MAX_PAYLOAD_CHARS: usize = 900_000;
/// The agents whose rows travel in the payload's `more` list, not in `days`. An app older than 2.5.10 draws an
/// agent it does not know in Claude's colour with Claude's character, and counts its tokens and hours as
/// Claude's for "favourite agent"; it ignores a key it does not know. So it shows nothing for them, and an app
/// that knows them adds the two lists together.
const MORE_AGENTS: [&str; 1] = [Agent::Muse.as_str()];
/// What the quarter hours always get of [`MAX_PAYLOAD_CHARS`], newest rows first, even when the day rows
/// alone would fill it: a long history then loses a few more old days instead of every recent quarter hour.
pub const QUARTERS_SHARE_CHARS: usize = 300_000;
/// One quarter hour. Every zone offset is a multiple of it, so a local time range is a run of UTC quarters.
const QUARTER_MS: f64 = 900_000.0;
const QUARTERS_PER_DAY: i32 = 96;
/// How long a Claude reply's first quarter hour is remembered, so that lines a later scan finds still count
/// there. A reply's lines are minutes apart at most.
const FIRST_QUARTER_KEPT: i32 = 8;
/// The 5-minute bitmap: 288 slots, MSB first.
pub(super) const BITS_LEN: usize = 36;

// ── hashes ──────────────────────────────────────────────────────────────────────────────────────

/// `h12(s)`: the first 12 characters of standard base64(SHA-1(s)), which are exactly its first 9 bytes.
pub type Hash9 = [u8; 9];

pub fn h12(s: &str) -> Hash9 {
    let digest = Sha1::digest(s.as_bytes());
    let mut out = [0u8; 9];
    for (o, d) in out.iter_mut().zip(digest.iter()) {
        *o = *d;
    }
    out
}

/// A dedupe key as stored in `k`, `ss` and `ko`: a real hash as its 9 bytes; anything else a hand-edited
/// file holds (TypeScript keeps any string) as the string itself.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Hash(Hash9),
    Other(Box<str>),
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_value(c: u8) -> Option<u32> {
    B64.iter()
        .position(|x| *x == c)
        .and_then(|p| u32::try_from(p).ok())
}

impl Key {
    /// Twelve standard-base64 characters are exactly nine bytes, so the round trip is lossless.
    pub fn from_text(s: &str) -> Key {
        let b = s.as_bytes();
        if b.len() == 12 {
            let mut out = [0u8; 9];
            let mut ok = true;
            for (chunk, dst) in b.chunks(4).zip(out.chunks_mut(3)) {
                let mut n = 0u32;
                for c in chunk {
                    match b64_value(*c) {
                        Some(v) => n = (n << 6) | v,
                        None => ok = false,
                    }
                }
                for (i, d) in dst.iter_mut().enumerate() {
                    *d = u8::try_from((n >> (16 - 8 * i)) & 0xff).unwrap_or(0);
                }
            }
            if ok {
                return Key::Hash(out);
            }
        }
        Key::Other(s.into())
    }

    fn push_json(&self, out: &mut String) {
        match self {
            Key::Hash(h) => {
                out.push('"');
                for chunk in h.chunks(3) {
                    let n = chunk.iter().fold(0u32, |n, b| (n << 8) | u32::from(*b));
                    for i in 0..4 {
                        let idx = usize::try_from((n >> (18 - 6 * i)) & 63).unwrap_or(0);
                        out.push(char::from(B64.get(idx).copied().unwrap_or(b'A')));
                    }
                }
                out.push('"');
            }
            Key::Other(s) => push_json_str(out, s),
        }
    }
}

// ── zone ────────────────────────────────────────────────────────────────────────────────────────

/// The IANA zone days are bucketed in: its name as stored and the rules it names.
#[derive(Debug, Clone)]
pub struct Zone {
    name: String,
    tz: TimeZone,
}

impl Zone {
    /// A zone by IANA name; `None` when unknown (TypeScript's `zoned(0, tz)` throwing).
    pub fn named(name: &str) -> Option<Zone> {
        let tz = match jiff::tz::db().get(name) {
            Ok(tz) => tz,
            Err(_) if name == "UTC" => TimeZone::UTC,
            Err(_) => return None,
        };
        Some(Zone {
            name: name.to_owned(),
            tz,
        })
    }

    /// The computer's zone (`Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC"`): `TZ`, else
    /// `/etc/localtime`; on Windows, `TZ`, else the zone Windows itself is set to (see [`Zone::system_with`]).
    pub fn system() -> Zone {
        let files = ZoneFiles::from_env(&crate::base::paths::process_env);
        Zone::system_with(
            &files,
            crate::base::paths::process_env("TZ").is_some(),
            Timestamp::now(),
        )
    }

    /// [`Zone::system`] over explicit sources.
    ///
    /// `TZ` set: jiff's reading of it (a name, a path or a POSIX rule). A POSIX rule such as `JST-9` has no
    /// name, and neither did TypeScript's (`Intl` answers `undefined`), so both bucket in UTC.
    ///
    /// `TZ` unset: `/etc/localtime`, named through a symlink into a `zoneinfo/` tree (jiff's own rule).
    /// NOM-262: a REGULAR file (a container's copied `/etc/localtime`) has no name that way, and the zone
    /// fell back to UTC and was pinned for good, where TypeScript's ICU named it by finding the zoneinfo file
    /// with the same bytes. Now, in that branch only: the byte-identical zoneinfo file, else
    /// `/etc/timezone` when its zone keeps the same offsets, else UTC as before.
    ///
    /// Windows has no `/etc/localtime`: jiff asks Windows for the computer's zone and maps its Windows name to
    /// the IANA one (NOM-319), so there it is always the first branch.
    fn system_with(files: &ZoneFiles, tz_set: bool, now: Timestamp) -> Zone {
        if tz_set || cfg!(windows) {
            return TimeZone::try_system()
                .ok()
                .and_then(Zone::from_named)
                .unwrap_or_else(Zone::utc);
        }
        if let Some(zone) = linked_zone(&files.localtime) {
            return zone;
        }
        let bytes = read_small(&files.localtime);
        let unnamed = bytes
            .as_deref()
            .and_then(|b| TimeZone::tzif("localtime", b).ok());
        bytes
            .as_deref()
            .and_then(zoneinfo_twin)
            .or_else(|| {
                let unnamed = unnamed.as_ref()?;
                named_by_file(&files.timezone).filter(|z| same_offsets(&z.tz, unnamed, now))
            })
            .unwrap_or_else(Zone::utc)
    }

    /// A zone that carries its IANA name.
    fn from_named(tz: TimeZone) -> Option<Zone> {
        let name = tz.iana_name()?.to_owned();
        Some(Zone { name, tz })
    }

    fn utc() -> Zone {
        Zone {
            name: "UTC".to_owned(),
            tz: TimeZone::UTC,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// `zoned(ts, tz)`: the local day and minute of the day of epoch-ms `ts`. Every zone offset (and so
    /// every local midnight and DST jump) sits on a UTC quarter hour, so the local fields of the quarter
    /// hour's start are read and the minutes since it added: TypeScript's exact arithmetic, which also
    /// fixes what happens in the rare historic zone that breaks the rule. `None` outside years 1000–9999
    /// (plan 5.6 D51).
    pub fn local(&self, ts: f64) -> Option<(Day, u32)> {
        if !ts.is_finite() {
            return None;
        }
        let q = (ts / QUARTER_MS).floor() * QUARTER_MS;
        let dt = self
            .tz
            .to_datetime(Timestamp::from_millisecond(js_exact_integer(q)?).ok()?);
        let day = Day::new(dt.year(), dt.month(), dt.day())?;
        let extra = js_exact_integer(((ts - q) / 60_000.0).floor())?;
        let minute = i64::from(dt.hour()) * 60 + i64::from(dt.minute()) + extra;
        Some((day, u32::try_from(minute).ok()?))
    }

    /// `localDate(ts, tz)`.
    pub fn local_date(&self, ts: f64) -> Option<Day> {
        self.local(ts).map(|(d, _)| d)
    }
}

/// Where the computer's zone is read from: `/etc/localtime` and `/etc/timezone`, each replaced by a test
/// seam when set (`NOMO_TEST_LOCALTIME`, `NOMO_TEST_TIMEZONE_FILE`; plan 6.3, inert unless set).
#[derive(Debug)]
pub struct ZoneFiles {
    localtime: std::path::PathBuf,
    timezone: std::path::PathBuf,
}

impl ZoneFiles {
    pub fn from_env(env: &impl crate::base::paths::EnvLookup) -> Self {
        let path = |seam: &str, default: &str| {
            std::path::PathBuf::from(
                env(seam)
                    .filter(|v| !v.is_empty())
                    .as_deref()
                    .unwrap_or(default),
            )
        };
        ZoneFiles {
            localtime: path("NOMO_TEST_LOCALTIME", "/etc/localtime"),
            timezone: path("NOMO_TEST_TIMEZONE_FILE", "/etc/timezone"),
        }
    }
}

/// jiff's `/etc/localtime` rule: a symlink whose target contains `zoneinfo/` names the zone after it, when
/// the database knows that name.
fn linked_zone(path: &std::path::Path) -> Option<Zone> {
    let target = std::fs::read_link(path).ok()?;
    let target = target.to_str()?;
    let at = target.rfind("zoneinfo/")?;
    let name = target.get(at + "zoneinfo/".len()..)?;
    jiff::tz::db().get(name).ok().and_then(Zone::from_named)
}

/// A zone file's bytes (a `TZif` file is a few KB; anything over 1 MiB is not one).
fn read_small(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    const MAX: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (u64::try_from(bytes.len()).ok()? <= MAX).then_some(bytes)
}

/// The zoneinfo directory jiff's database reads: `TZDIR`, else the first of its default directories.
fn zoneinfo_root() -> Option<std::path::PathBuf> {
    let tzdir = crate::base::paths::process_env("TZDIR").map(std::path::PathBuf::from);
    tzdir
        .into_iter()
        .chain(
            [
                "/usr/share/zoneinfo",
                "/usr/share/lib/zoneinfo",
                "/etc/zoneinfo",
            ]
            .map(std::path::PathBuf::from),
        )
        .find(|dir| dir.is_dir())
}

/// ICU's `searchForTZFile`: the database zone whose file has exactly these bytes. Aliases share a file
/// (`Asia/Tokyo`, `Japan`), so the pick is fixed: a copy of UTC's file is `UTC`, the name it was always
/// pinned as; otherwise a name the tree's `zone1970.tab` (else `zone.tab`) lists, the canonical ones
/// (`Asia/Tokyo`, `Europe/Kyiv`, never `US/Eastern` or `Europe/Kiev`), then the shortest, then the first
/// in order.
/// `localtime`, `posixrules` and `Factory` are never names (jiff already skips `posix/` and `right/`).
fn zoneinfo_twin(bytes: &[u8]) -> Option<Zone> {
    const UTC_FILES: [&str; 8] = [
        "UTC",
        "Etc/UTC",
        "Etc/UCT",
        "Etc/Universal",
        "Etc/Zulu",
        "UCT",
        "Universal",
        "Zulu",
    ];
    let root = zoneinfo_root()?;
    let len = u64::try_from(bytes.len()).ok()?;
    let db = jiff::tz::db();
    let names: Vec<String> = db
        .available()
        .map(|name| name.as_str().to_owned())
        .filter(|name| !matches!(name.as_str(), "localtime" | "posixrules" | "Factory"))
        .filter(|name| {
            let path = root.join(name);
            std::fs::metadata(&path).is_ok_and(|m| m.len() == len)
                && read_small(&path).is_some_and(|b| b == bytes)
        })
        .collect();
    if names.iter().any(|n| UTC_FILES.contains(&n.as_str())) {
        return Some(Zone::utc());
    }
    let canonical = canonical_names(&root);
    names
        .iter()
        .filter_map(|name| Zone::named(name))
        .min_by(|a, b| {
            let rank = |z: &Zone| (!canonical.contains(&z.name), z.name.len());
            rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
        })
}

/// The canonical zone names a zoneinfo tree lists (the third column of `zone1970.tab`, else `zone.tab`).
fn canonical_names(root: &std::path::Path) -> std::collections::HashSet<String> {
    ["zone1970.tab", "zone.tab"]
        .iter()
        .find_map(|tab| read_small(&root.join(tab)))
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map_or_else(std::collections::HashSet::new, |text| {
            text.lines()
                .filter(|line| !line.starts_with('#'))
                .filter_map(|line| line.split('\t').nth(2))
                .map(str::to_owned)
                .collect()
        })
}

/// `/etc/timezone` (Debian's one-line zone name), when the database knows it.
fn named_by_file(path: &std::path::Path) -> Option<Zone> {
    let text = String::from_utf8(read_small(path)?).ok()?;
    let name = text.lines().next()?.trim();
    jiff::tz::db().get(name).ok().and_then(Zone::from_named)
}

/// Do two zones keep the same UTC offset now and half a year either side (both seasons)? A named zone
/// from `/etc/timezone` is trusted only then: the file is often left stale in a container whose
/// `/etc/localtime` was replaced.
fn same_offsets(a: &TimeZone, b: &TimeZone, now: Timestamp) -> bool {
    const HALF_YEAR_S: i64 = 182 * 86_400;
    [-HALF_YEAR_S, 0, HALF_YEAR_S].iter().all(|&d| {
        Timestamp::from_second(now.as_second().saturating_add(d))
            .is_ok_and(|t| a.to_offset(t) == b.to_offset(t))
    })
}

/// A local calendar day, printed `YYYY-MM-DD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Day(Date);

impl Day {
    fn new(year: i16, month: i8, day: i8) -> Option<Day> {
        if !(1000..=9999).contains(&year) {
            return None;
        }
        Date::new(year, month, day).ok().map(Day)
    }

    /// The calendar day `step` days away (zone-free date arithmetic, as `Date.UTC` does).
    fn add(self, step: i32) -> Option<Day> {
        let d = self.0.checked_add(jiff::Span::new().days(step)).ok()?;
        Day::new(d.year(), d.month(), d.day())
    }
}

impl std::fmt::Display for Day {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02}",
            self.0.year(),
            self.0.month(),
            self.0.day()
        )
    }
}

// ── rows ────────────────────────────────────────────────────────────────────────────────────────

/// One model's sums in a row (`u[model]`); `r` once any reasoning was counted.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ModelTokens {
    pub i: f64,
    pub o: f64,
    pub cw: f64,
    pub cr: f64,
    pub r: Option<f64>,
}

/// A `ko` value: what a Claude message id has added so far. `[o, r]` today; a bare number (2.4.x–2.5.1)
/// is the output alone; anything else is kept as its JSON text and reads as "no baseline".
#[derive(Debug, Clone, PartialEq)]
pub enum Ko {
    Pair {
        o: f64,
        r: f64,
        /// The quarter hour of the line seen first, where later growth counts too. In the file it is under
        /// `kq`, never in the `[o, r]` pair: older engines read a pair of any other length as "no
        /// baseline". `None`: not known, or forgotten ([`FIRST_QUARTER_KEPT`]).
        quarter: Option<i32>,
    },
    Bare(f64),
    Raw(Box<str>),
}

/// `q`: (UTC quarter hour since 1970, position in the row's `u`) → the tokens counted there. The map keeps
/// it in that order, so its text is the same however the events arrived.
pub type Quarters = BTreeMap<(i32, usize), Tokens>;

/// The dedupe state of a hot row, and its tokens per quarter hour.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hot {
    pub k: IndexSet<Key>,
    pub ss: IndexSet<Key>,
    pub ko: IndexMap<Key, Ko>,
    pub q: Quarters,
}

impl Hot {
    /// A model was inserted at `at` in `u`: the entries of the models behind it move up with them.
    fn shift_models(&mut self, at: usize) {
        self.q = std::mem::take(&mut self.q)
            .into_iter()
            .map(|((quarter, m), t)| ((quarter, if m >= at { m + 1 } else { m }), t))
            .collect();
    }

    /// Forget the first quarter hour of every reply that began before `oldest`.
    fn forget_first_quarters(&mut self, oldest: i32) {
        for ko in self.ko.values_mut() {
            if let Ko::Pair { quarter, .. } = ko
                && quarter.is_some_and(|q| q < oldest)
            {
                *quarter = None;
            }
        }
    }
}

/// One `(day, agent)` row. `a` stays text: a file from an older build may hold an agent this one does not
/// count (`grokbot`), and its rows are kept and uploaded as they are.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub d: String,
    pub a: String,
    pub s: i64,
    pub t: i64,
    pub bits: [u8; BITS_LEN],
    /// Model → sums, in JavaScript property order (array-index names first).
    pub u: Vec<(String, ModelTokens)>,
    /// Present ⇔ hot.
    pub hot: Option<Box<Hot>>,
}

impl Row {
    /// `model`'s position in `u` and its sums, added empty when new.
    fn model(&mut self, model: &str) -> Option<(usize, &mut ModelTokens)> {
        let at = if let Some(at) = self.u.iter().position(|(m, _)| m == model) {
            at
        } else {
            let at = js_insert_position(&self.u, model);
            let last = at == self.u.len();
            self.u
                .insert(at, (model.to_owned(), ModelTokens::default()));
            if !last && let Some(hot) = self.hot.as_mut() {
                hot.shift_models(at);
            }
            at
        };
        self.u.get_mut(at).map(|(_, m)| (at, m))
    }

    /// Drop the models that counted no token. The quarter hours of the models behind one move up with them;
    /// it has none of its own.
    pub(super) fn drop_empty_models(&mut self) {
        let mut at = 0;
        while let Some((_, m)) = self.u.get(at) {
            let sums = [m.i, m.o, m.cw, m.cr, m.r.unwrap_or(0.0)];
            if sums.iter().any(|n| *n != 0.0) {
                at += 1;
                continue;
            }
            self.u.remove(at);
            if let Some(hot) = self.hot.as_mut() {
                hot.q = std::mem::take(&mut hot.q)
                    .into_iter()
                    .map(|((quarter, m), t)| ((quarter, if m > at { m - 1 } else { m }), t))
                    .collect();
            }
        }
    }

    /// Add `t` to the quarter hour's entry for the model at `at` in `u`. Nothing without a known quarter
    /// hour, or with no tokens.
    fn count_quarter(&mut self, quarter: Option<i32>, at: usize, t: &Tokens) {
        let (Some(quarter), Some(hot)) = (quarter, self.hot.as_mut()) else {
            return;
        };
        if *t == Tokens::default() {
            return;
        }
        let sum = hot.q.entry((quarter, at)).or_default();
        sum.i += t.i;
        sum.o += t.o;
        sum.cw += t.cw;
        sum.cr += t.cr;
        sum.r += t.r;
    }
}

#[cfg(test)]
impl Row {
    /// Whether the row is complete as the phone tells it: its quarter hours add up to its day, per model.
    pub fn quarters_add_up(&self) -> bool {
        let mut sums = vec![Tokens::default(); self.u.len()];
        for ((_, at), t) in self.hot.iter().flat_map(|h| &h.q) {
            let sum = &mut sums[*at];
            sum.i += t.i;
            sum.o += t.o;
            sum.cw += t.cw;
            sum.cr += t.cr;
            sum.r += t.r;
        }
        self.u.iter().zip(sums).all(|((_, m), q)| {
            let day = Tokens {
                i: m.i,
                o: m.o,
                cw: m.cw,
                cr: m.cr,
                r: m.r.unwrap_or(0.0),
            };
            day == q
        })
    }
}

/// Mark the 5 minutes that hold `minute` of the day: slots 0..287, MSB first in each byte. A slot past the
/// end is ignored, as a typed array ignores it.
pub(super) fn set_slot(bits: &mut [u8; BITS_LEN], minute: u32) {
    let slot = minute / 5;
    if let Some(byte) = bits.get_mut(usize::try_from(slot >> 3).unwrap_or(usize::MAX)) {
        *byte |= 0x80 >> (slot & 7);
    }
}

/// The UTC quarter hour `ts` falls in: whole quarter hours since 1970.
fn quarter_at(ts: f64) -> Option<i32> {
    i32::try_from(js_exact_integer((ts / QUARTER_MS).floor())?).ok()
}

/// The quarter hour an event's tokens count in; `None` when its time is only guessed.
fn event_quarter(ev: &Event<'_>) -> Option<i32> {
    match ev.timing {
        Timing::Own => quarter_at(ev.ts),
        Timing::Guessed => None,
    }
}

/// The quarter hours a row of day `d` can hold, with room to spare: its local day in any zone, and the day
/// either side (a reply that grew across midnight). What bounds `q` read from a file.
fn quarters_near(d: &str) -> Option<Range<i32>> {
    let midnight = d
        .parse::<Date>()
        .ok()?
        .to_zoned_datetime(TimeZone::UTC)
        .ok()?
        .timestamp()
        .as_second();
    let first = i32::try_from(midnight.div_euclid(900)).ok()?;
    Some(first - 2 * QUARTERS_PER_DAY..first + 3 * QUARTERS_PER_DAY)
}

/// Where a new key lands in a JavaScript object: an array-index key among the leading index keys in
/// ascending order, any other key last.
fn js_insert_position(u: &[(String, ModelTokens)], key: &str) -> usize {
    match array_index(key) {
        Some(n) => u
            .iter()
            .take_while(|(k, _)| array_index(k).is_some_and(|m| m < n))
            .count(),
        None => u.len(),
    }
}

/// The scanner's whole state (`State`).
#[derive(Debug, Clone)]
pub struct State {
    pub last_upload: f64,
    pub last_hash: String,
    /// The pairing the last upload went to (the relay keeps the blob per pairing).
    pub last_pairing: String,
    /// The plugin version that made the last upload (`""` in older files = a different version; also set to
    /// `""` when rows were cleaned, so they go out without the wait).
    pub last_version: String,
    /// Seconds until the next upload, as the relay's last answer asked (`nextUploadSec`,
    /// [`upload_every_sec`]). In the file only while it is not the usual [`UPLOAD_EVERY_SEC`].
    pub next_upload_sec: f64,
    pub tz: Zone,
    rows: IndexMap<String, Row>,
    /// Saves write the first quarter hour (`kq`) only of replies from here on ([`State::scan_started`]).
    first_quarters_from: i32,
}

/// The upload payload's exact text and the hash of its `days` (`payloadHash`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    pub text: String,
    pub hash: String,
}

fn row_key(d: &str, a: &str) -> String {
    let mut key = String::with_capacity(d.len() + a.len() + 1);
    key.push_str(d);
    key.push('|');
    key.push_str(a);
    key
}

fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

impl State {
    /// `emptyState()`: no rows, days bucketed in `tz`.
    pub fn empty(tz: Zone) -> State {
        State {
            last_upload: 0.0,
            last_hash: String::new(),
            last_pairing: String::new(),
            last_version: String::new(),
            next_upload_sec: UPLOAD_EVERY_SEC,
            tz,
            first_quarters_from: i32::MIN,
            rows: IndexMap::new(),
        }
    }

    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.rows.values()
    }

    pub(super) fn rows_mut(&mut self) -> impl Iterator<Item = &mut Row> {
        self.rows.values_mut()
    }

    /// Delete `agent`'s hot rows in which nothing is counted any more.
    pub(super) fn drop_empty_rows(&mut self, agent: Agent) {
        self.rows.retain(|_, r| {
            let empty = r.s == 0 && r.t == 0 && r.u.is_empty();
            let no_ids = r.hot.as_ref().is_some_and(|h| h.k.is_empty());
            !(r.a == agent.as_str() && empty && no_ids)
        });
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Does any row belong to `agent` (the SQLite readers then re-query only the hot window)?
    pub fn has_agent(&self, agent: Agent) -> bool {
        self.rows.values().any(|r| r.a == agent.as_str())
    }

    /// Does a hot row of `agent` hold `hash` (the Codex backfill's "already counted" test, and D4's)?
    pub fn hot_holds(&self, agent: Agent, hash: &Hash9) -> bool {
        let key = Key::Hash(*hash);
        self.rows
            .values()
            .any(|r| r.a == agent.as_str() && r.hot.as_ref().is_some_and(|h| h.k.contains(&key)))
    }

    /// `addEvent`: fold one event in. Whether it counted (false = duplicate, frozen day or bad time).
    ///
    /// CC writes one line per content block of a message, repeating message.id + requestId; output (and
    /// its reasoning part) only GROWS on later lines. So a repeated CC id adds the growth, tracked in
    /// `ko`: idempotent across re-reads and lines split across scans. The lines of one message can
    /// straddle local midnight: the id is looked up on the neighbouring days too, so it counts once, on
    /// the day of the line seen first.
    pub fn add_event(&mut self, ev: &Event<'_>) -> bool {
        // A finite ts can still be past Date's range (±8.64e15): refused for every agent.
        if !ev.ts.is_finite() || ev.ts.abs() > 8.64e15 {
            return false;
        }
        let Some((day, minute)) = self.tz.local(ev.ts) else {
            return false;
        };
        let id = Key::Hash(h12(&ev.id));
        let agent = ev.agent.as_str();
        let d = day.to_string();
        let key = row_key(&d, agent);
        if let Some(row) = self.rows.get_mut(&key)
            && row.hot.as_ref().is_some_and(|h| h.k.contains(&id))
        {
            return grow(row, id, ev);
        }
        for step in [-1, 1] {
            let Some(nb) = day.add(step) else { continue };
            if let Some(row) = self.rows.get_mut(&row_key(&nb.to_string(), agent))
                && row.hot.as_ref().is_some_and(|h| h.k.contains(&id))
            {
                return grow(row, id, ev);
            }
        }
        let quarter = event_quarter(ev);
        let row = self.rows.entry(key).or_insert_with(|| Row {
            d,
            a: agent.to_owned(),
            s: 0,
            t: 0,
            bits: [0; BITS_LEN],
            u: Vec::new(),
            hot: Some(Box::default()),
        });
        let Some(hot) = row.hot.as_mut() else {
            return false; // frozen
        };
        if ev.agent == Agent::Claude
            && let Some(t) = &ev.tokens
        {
            let first = Ko::Pair {
                o: t.o,
                r: t.r,
                quarter,
            };
            hot.ko.insert(id.clone(), first);
        }
        hot.k.insert(id);
        if !ev.session_id.is_empty() {
            hot.ss.insert(Key::Hash(h12(&ev.session_id)));
            row.s = i64::try_from(hot.ss.len()).unwrap_or(i64::MAX);
        }
        if ev.kind == Kind::Turn {
            row.t += 1;
        }
        if let Some(t) = &ev.tokens {
            let model = model_name(ev);
            if let Some((at, m)) = row.model(model) {
                m.i += t.i;
                m.o += t.o;
                m.cw += t.cw;
                m.cr += t.cr;
                if t.r != 0.0 && !t.r.is_nan() {
                    m.r = Some(m.r.unwrap_or(0.0) + t.r);
                }
                row.count_quarter(quarter, at, t);
            }
        }
        set_slot(&mut row.bits, minute);
        true
    }

    /// A scan at `now` begins: its checkpoint saves leave out where older replies began, as `freeze` does at
    /// its end. A first scan would otherwise write that for every reply of the hot days into each save.
    pub fn scan_started(&mut self, now: f64) {
        self.first_quarters_from = first_quarters_kept_from(now);
    }

    /// `freeze`: drop dedupe state and quarter hours from rows older than [`HOT_DAYS`] (they accept nothing
    /// more) and delete rows past [`MAX_DAYS`]. Also forgets where replies too old to grow began.
    pub fn freeze(&mut self, now: f64) {
        let (Some(hot), Some(keep)) = (
            self.tz.local_date(now - HOT_DAYS * DAY_MS),
            self.tz.local_date(now - MAX_DAYS * DAY_MS),
        ) else {
            return;
        };
        let (hot, keep) = (hot.to_string(), keep.to_string());
        let oldest = first_quarters_kept_from(now);
        self.rows.retain(|_, row| {
            if row.d < keep {
                return false;
            }
            if row.d < hot {
                row.hot = None;
            } else if let Some(hot) = row.hot.as_mut() {
                hot.forget_first_quarters(oldest);
            }
            true
        });
    }

    /// `serializeState`: the exact text of `activity-days.json`.
    pub fn serialize(&self) -> String {
        let mut out = String::with_capacity(4096 + self.rows.len() * 256);
        out.push_str("{\"v\":1,\"lastUpload\":");
        out.push_str(&js_number_text(self.last_upload));
        out.push_str(",\"lastHash\":");
        push_json_str(&mut out, &self.last_hash);
        out.push_str(",\"lastPairing\":");
        push_json_str(&mut out, &self.last_pairing);
        out.push_str(",\"lastVersion\":");
        push_json_str(&mut out, &self.last_version);
        if self.next_upload_sec < UPLOAD_EVERY_SEC {
            out.push_str(",\"nextUploadSec\":");
            out.push_str(&js_number_text(self.next_upload_sec));
        }
        out.push_str(",\"tz\":");
        push_json_str(&mut out, &self.tz.name);
        out.push_str(",\"days\":[");
        for (n, row) in self.rows.values().enumerate() {
            if n > 0 {
                out.push(',');
            }
            push_row_head(&mut out, row);
            out.push_str(",\"u\":{");
            for (i, (model, m)) in row.u.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_json_str(&mut out, model);
                out.push(':');
                push_model_tokens(&mut out, m);
            }
            out.push('}');
            if let Some(hot) = &row.hot {
                out.push_str(",\"k\":");
                push_keys(&mut out, &hot.k);
                out.push_str(",\"ss\":");
                push_keys(&mut out, &hot.ss);
                out.push_str(",\"ko\":{");
                for (i, (key, ko)) in hot.ko.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    key.push_json(&mut out);
                    out.push(':');
                    match ko {
                        Ko::Pair { o, r, .. } => {
                            let _ = write!(out, "[{},{}]", js_number_text(*o), js_number_text(*r));
                        }
                        Ko::Bare(n) => out.push_str(&js_number_text(*n)),
                        Ko::Raw(text) => out.push_str(text),
                    }
                }
                out.push('}');
                push_quarters(&mut out, &hot.q);
                push_first_quarters(&mut out, &hot.ko, self.first_quarters_from);
            }
            out.push('}');
        }
        out.push_str("]}");
        out
    }

    /// `parseState`: tolerant. Unparseable text is the empty state in `default_zone`; a file without a
    /// (known) `tz` adopts `default_zone` once, and its rows stay where they are. Shapes no writer of this
    /// file ever produced are normalised as plan 5.6 D50 lists.
    pub fn parse(text: &str, default_zone: Zone) -> State {
        let mut scratch = None;
        let Some(file) = from_object_text::<FileState<'_>>(text, &mut scratch) else {
            return State::empty(default_zone);
        };
        // A throw anywhere in TypeScript's parse returned `emptyState()`, in the computer's zone.
        let FileDays::Rows(rows) = file.days else {
            return State::empty(default_zone);
        };
        let tz = file.tz.get().and_then(Zone::named).unwrap_or(default_zone);
        let mut state = State::empty(tz);
        let n = to_number(&file.last_upload);
        state.last_upload = if n.is_nan() || n == 0.0 { 0.0 } else { n };
        file.last_hash
            .get()
            .unwrap_or("")
            .clone_into(&mut state.last_hash);
        file.last_pairing
            .get()
            .unwrap_or("")
            .clone_into(&mut state.last_pairing);
        file.last_version
            .get()
            .unwrap_or("")
            .clone_into(&mut state.last_version);
        state.next_upload_sec = upload_every_sec(file.next_upload_sec.0);
        for r in rows {
            let Some(row) = r.and_then(FileRow::into_row) else {
                continue;
            };
            // `Map.set`: a repeated key keeps its first slot and takes the last row.
            state.rows.insert(row_key(&row.d, &row.a), row);
        }
        state
    }

    /// `buildPayload` + `payloadHash`: days sorted by day then agent, `u` as a list, `mid` last. The rows of
    /// [`MORE_AGENTS`] go in `more`, same shape, left out when there is none; the trimming below counts both lists.
    ///
    /// Over [`MAX_PAYLOAD_CHARS`] it is trimmed: the quarter hours, newest rows first, get what the day rows
    /// leave and never less than [`QUARTERS_SHARE_CHARS`] (a row has all of its `q` or none); then the
    /// oldest days are dropped until the rest fits (at least one is kept). Every row is written once, and
    /// quarter hours only until their share is full.
    pub fn build_payload(&self, now: f64, mid: Option<&str>) -> Payload {
        let mut rows: Vec<&Row> = self.rows.values().collect();
        rows.sort_by(|x, y| x.d.cmp(&y.d).then_with(|| x.a.cmp(&y.a)));
        let mut days: Vec<PayloadDay> = rows.iter().map(|r| PayloadDay::of(r)).collect();
        // JSON.stringify(days).length: brackets, commas, and each day's UTF-16 length.
        let mut total =
            2 + days.iter().map(|d| d.chars).sum::<usize>() + days.len().saturating_sub(1);
        let mut share = QUARTERS_SHARE_CHARS.max(MAX_PAYLOAD_CHARS.saturating_sub(total));
        for (row, day) in rows.iter().zip(&mut days).rev() {
            let Some(hot) = &row.hot else { continue };
            let mut q = String::new();
            push_quarters(&mut q, &hot.q);
            let chars = q.len(); // digits and punctuation: one UTF-16 unit each
            if chars > share {
                break;
            }
            share -= chars;
            total += chars;
            day.chars += chars;
            day.q = q;
        }
        let mut first = 0;
        while days.len() - first > 1 && total > MAX_PAYLOAD_CHARS {
            total -= days.get(first).map_or(0, |d| d.chars) + 1;
            first += 1;
        }
        let kept = || rows.iter().zip(&days).skip(first);
        let list = |more: bool| {
            let days = kept().filter(move |(r, _)| MORE_AGENTS.contains(&r.a.as_str()) == more);
            days_json(days.map(|(_, d)| d), total + 2)
        };
        let days_text = list(false);
        let more_text = kept()
            .any(|(r, _)| MORE_AGENTS.contains(&r.a.as_str()))
            .then(|| list(true));
        let mut sha = Sha1::new_with_prefix(days_text.as_bytes());
        if let Some(more) = &more_text {
            sha.update(more.as_bytes());
        }
        let hash = crate::crypto::hex(&sha.finalize());
        let mut text =
            String::with_capacity(days_text.len() + more_text.as_deref().map_or(0, str::len) + 128);
        text.push_str("{\"v\":1,\"gen\":");
        text.push_str(&js_number_text(now));
        text.push_str(",\"tz\":");
        push_json_str(&mut text, &self.tz.name);
        text.push_str(",\"days\":");
        text.push_str(&days_text);
        if let Some(more) = &more_text {
            text.push_str(",\"more\":");
            text.push_str(more);
        }
        if let Some(mid) = mid.filter(|m| !m.is_empty()) {
            text.push_str(",\"mid\":");
            push_json_str(&mut text, mid);
        }
        text.push('}');
        Payload { text, hash }
    }

    /// This state as an engine without quarter hours would hold it.
    #[cfg(test)]
    #[must_use]
    pub fn without_quarters(&self) -> State {
        let mut state = self.clone();
        for hot in state.rows.values_mut().filter_map(|r| r.hot.as_mut()) {
            hot.q.clear();
            hot.forget_first_quarters(i32::MAX);
        }
        state
    }
}

/// A list of payload days, as JSON.
fn days_json<'a>(days: impl Iterator<Item = &'a PayloadDay>, capacity: usize) -> String {
    let mut out = String::with_capacity(capacity);
    out.push('[');
    for (n, d) in days.enumerate() {
        if n > 0 {
            out.push(',');
        }
        out.push_str(&d.text);
        out.push_str(&d.q);
        out.push('}');
    }
    out.push(']');
    out
}

/// The longest model name kept, in bytes (the longest real ones, AWS resource names, are under 200). A name
/// comes from a log file, and one of megabytes would make the whole upload too large to be accepted.
const MODEL_NAME_MAX: usize = 256;

/// The model an event counts for: its name, cut to [`MODEL_NAME_MAX`], or `unknown`.
fn model_name<'a>(ev: &'a Event<'_>) -> &'a str {
    let name = ev.model.as_deref().filter(|m| !m.is_empty());
    name.map_or("unknown", |m| {
        m.get(..m.floor_char_boundary(MODEL_NAME_MAX)).unwrap_or(m)
    })
}

/// `grow`: a repeated id on a hot row. Only a CC assistant line can carry more (output, reasoning); any
/// other repeat is a duplicate. With no baseline for a part (an id counted by 2.3.6, no `ko`; a bare
/// number from 2.4.x–2.5.1, no reasoning) this line becomes it: a re-read starts at the top of the file,
/// and the top line is what was counted then. The growth counts in the quarter hour of the line seen first,
/// or in this line's own when that is not known.
fn grow(row: &mut Row, id: Key, ev: &Event<'_>) -> bool {
    let (Agent::Claude, Some(t)) = (ev.agent, &ev.tokens) else {
        return false;
    };
    let Some(hot) = row.hot.as_mut() else {
        return false;
    };
    let (o, r) = (t.o, t.r);
    let (po, pr, quarter) = match hot.ko.get(&id) {
        Some(Ko::Pair { o, r, quarter }) => (*o, *r, *quarter),
        Some(Ko::Bare(po)) => (*po, r, None),
        Some(Ko::Raw(_)) | None => (o, r, None),
    };
    let grown = Ko::Pair {
        o: js_max(o, po),
        r: js_max(r, pr),
        quarter,
    };
    hot.ko.insert(id, grown);
    if o <= po && r <= pr {
        return false;
    }
    let model = model_name(ev);
    if let Some((at, m)) = row.model(model) {
        if o > po {
            m.o += o - po;
        }
        if r > pr {
            m.r = Some(m.r.unwrap_or(0.0) + r - pr);
        }
        let more = Tokens {
            o: (o - po).max(0.0),
            r: (r - pr).max(0.0),
            ..Tokens::default()
        };
        row.count_quarter(quarter.or_else(|| event_quarter(ev)), at, &more);
    }
    true
}

// ── JSON text ───────────────────────────────────────────────────────────────────────────────────

/// A JSON string exactly as `JSON.stringify` writes it.
pub fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_row_head(out: &mut String, row: &Row) {
    out.push_str("{\"d\":");
    push_json_str(out, &row.d);
    out.push_str(",\"a\":");
    push_json_str(out, &row.a);
    let _ = write!(out, ",\"s\":{},\"t\":{},\"b\":\"", row.s, row.t);
    out.push_str(&crate::crypto::b64::encode_std(&row.bits));
    out.push('"');
}

fn push_model_tokens(out: &mut String, m: &ModelTokens) {
    let _ = write!(
        out,
        "{{\"i\":{},\"o\":{},\"cw\":{},\"cr\":{}",
        js_number_text(m.i),
        js_number_text(m.o),
        js_number_text(m.cw),
        js_number_text(m.cr)
    );
    if let Some(r) = m.r {
        let _ = write!(out, ",\"r\":{}", js_number_text(r));
    }
    out.push('}');
}

fn push_keys(out: &mut String, keys: &IndexSet<Key>) {
    out.push('[');
    for (i, k) in keys.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        k.push_json(out);
    }
    out.push(']');
}

/// `,"q":[[quarter, model, i, o, cw, cr, r], …]`, in the state file and on the wire; nothing when there is
/// none. `model` is a position in the row's `u`, whose order is the same in both.
fn push_quarters(out: &mut String, q: &Quarters) {
    if q.is_empty() {
        return;
    }
    out.push_str(",\"q\":[");
    for (n, ((quarter, model), t)) in q.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "[{quarter},{model},{},{},{},{},{}]",
            js_number_text(t.i),
            js_number_text(t.o),
            js_number_text(t.cw),
            js_number_text(t.cr),
            js_number_text(t.r)
        );
    }
    out.push(']');
}

/// The oldest first quarter hour still remembered at `now`.
fn first_quarters_kept_from(now: f64) -> i32 {
    quarter_at(now).map_or(i32::MIN, |q| q.saturating_sub(FIRST_QUARTER_KEPT))
}

/// `,"kq":{"<ko key>": quarter, …}`: the first quarter hour of the replies that may still grow.
fn push_first_quarters(out: &mut String, ko: &IndexMap<Key, Ko>, from: i32) {
    let known = ko.iter().filter_map(|(key, ko)| match ko {
        Ko::Pair {
            quarter: Some(quarter),
            ..
        } => (*quarter >= from).then_some((key, quarter)),
        _ => None,
    });
    let mut any = false;
    for (key, quarter) in known {
        out.push_str(if any { "," } else { ",\"kq\":{" });
        any = true;
        key.push_json(out);
        let _ = write!(out, ":{quarter}");
    }
    if any {
        out.push('}');
    }
}

/// One day of the wire payload, `{d,a,s,t,b,u:[{m,i,o,cw,cr,r?}],q?}`, as [`State::build_payload`] fits it.
struct PayloadDay {
    /// The row up to and with `u`, without the closing brace.
    text: String,
    /// Its quarter hours ([`push_quarters`]); empty until they are found to fit.
    q: String,
    /// The whole day's length in UTF-16 units, brace included.
    chars: usize,
}

impl PayloadDay {
    fn of(row: &Row) -> PayloadDay {
        let text = payload_day(row);
        let chars = utf16_len(&text) + 1;
        PayloadDay {
            text,
            q: String::new(),
            chars,
        }
    }
}

/// `{d,a,s,t,b,u:[{m,i,o,cw,cr,r?}]` (`r` only when non-zero), the object left open.
fn payload_day(row: &Row) -> String {
    let mut out = String::with_capacity(128 + row.u.len() * 96);
    push_row_head(&mut out, row);
    out.push_str(",\"u\":[");
    for (i, (model, m)) in row.u.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"m\":");
        push_json_str(&mut out, model);
        let _ = write!(
            out,
            ",\"i\":{},\"o\":{},\"cw\":{},\"cr\":{}",
            js_number_text(m.i),
            js_number_text(m.o),
            js_number_text(m.cw),
            js_number_text(m.cr)
        );
        if let Some(r) = m.r.filter(|r| *r != 0.0 && !r.is_nan()) {
            let _ = write!(out, ",\"r\":{}", js_number_text(r));
        }
        out.push('}');
    }
    out.push(']');
    out
}

// ── the file, deserialized without a tree ───────────────────────────────────────────────────────

#[derive(Deserialize)]
struct FileState<'a> {
    #[serde(borrow, default, rename = "lastUpload")]
    last_upload: JsPrim<'a>,
    #[serde(borrow, default, rename = "lastHash")]
    last_hash: LenientStr<'a>,
    #[serde(borrow, default, rename = "lastPairing")]
    last_pairing: LenientStr<'a>,
    #[serde(borrow, default, rename = "lastVersion")]
    last_version: LenientStr<'a>,
    #[serde(default, rename = "nextUploadSec")]
    next_upload_sec: LenientNumber,
    #[serde(borrow, default)]
    tz: LenientStr<'a>,
    #[serde(borrow, default)]
    days: FileDays<'a>,
}

/// `o.days ?? []`, iterated: an array of rows, absent or null is none, and anything else made
/// TypeScript's `for…of` throw, which reads the whole file as the empty state.
enum FileDays<'a> {
    Rows(Vec<Option<FileRow<'a>>>),
    NotIterable,
}

impl Default for FileDays<'_> {
    fn default() -> Self {
        FileDays::Rows(Vec::new())
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for FileDays<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = <&'a RawValue>::deserialize(d)?;
        let text = raw.get();
        if text == "null" {
            return Ok(FileDays::Rows(Vec::new()));
        }
        if !text.starts_with('[') {
            return Ok(FileDays::NotIterable);
        }
        let items: Vec<&'a RawValue> =
            serde_json::from_str(text).map_err(serde::de::Error::custom)?;
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let text = item.get();
            if text == "null" {
                // `r.d` on null threw: the whole file read as empty.
                return Ok(FileDays::NotIterable);
            }
            rows.push(if text.starts_with('{') {
                Some(serde_json::from_str::<FileRow<'a>>(text).map_err(serde::de::Error::custom)?)
            } else {
                None // D50: a non-object row is dropped
            });
        }
        Ok(FileDays::Rows(rows))
    }
}

#[derive(Deserialize)]
struct FileRow<'a> {
    #[serde(borrow, default)]
    d: JsPrim<'a>,
    #[serde(borrow, default)]
    a: JsPrim<'a>,
    #[serde(borrow, default)]
    s: JsPrim<'a>,
    #[serde(borrow, default)]
    t: JsPrim<'a>,
    #[serde(borrow, default)]
    b: JsPrim<'a>,
    #[serde(borrow, default)]
    u: Option<&'a RawValue>,
    #[serde(borrow, default)]
    k: Option<&'a RawValue>,
    #[serde(borrow, default)]
    ss: Option<&'a RawValue>,
    #[serde(borrow, default)]
    ko: Option<&'a RawValue>,
    #[serde(borrow, default)]
    q: Option<&'a RawValue>,
    #[serde(borrow, default)]
    kq: Option<&'a RawValue>,
}

impl FileRow<'_> {
    /// A row as `parseState` builds it; `None` for a row with a non-string day or agent (D50).
    fn into_row(self) -> Option<Row> {
        let (JsPrim::Str(day), JsPrim::Str(agent)) = (self.d, self.a) else {
            return None;
        };
        let mut bits = [0u8; BITS_LEN];
        // D50: a bitmap that is not a string reads as empty.
        let bitmap = self.b.as_str().unwrap_or("");
        for (dst, src) in bits.iter_mut().zip(node_base64_decode(bitmap)) {
            *dst = src;
        }
        let models = self.u.map_or_else(Vec::new, |raw| parse_models(raw.get()));
        let near = quarters_near(&day).unwrap_or_default();
        let hot = self.k.and_then(|raw| parse_keys(raw.get())).map(|k| {
            let ss = self
                .ss
                .and_then(|raw| parse_keys(raw.get()))
                .unwrap_or_default();
            let mut ko = self
                .ko
                .map_or_else(IndexMap::new, |raw| parse_ko(raw.get()));
            if let Some(raw) = self.kq {
                read_first_quarters(&mut ko, raw.get(), &near);
            }
            let quarters = self.q.map_or_else(Quarters::new, |raw| {
                parse_quarters(raw.get(), &near, models.len())
            });
            Box::new(Hot {
                k,
                ss,
                ko,
                q: quarters,
            })
        });
        Some(Row {
            d: day.into_owned(),
            a: agent.into_owned(),
            s: to_int32(&self.s),
            t: to_int32(&self.t),
            bits,
            u: models,
            hot,
        })
    }
}

/// `Number(x)`.
fn to_number(x: &JsPrim<'_>) -> f64 {
    match x {
        JsPrim::Undefined | JsPrim::Object => f64::NAN,
        JsPrim::Null | JsPrim::Bool(false) => 0.0,
        JsPrim::Bool(true) => 1.0,
        JsPrim::Num(n) => *n,
        JsPrim::Str(s) => js_to_number(s),
        JsPrim::Array(joined) => js_to_number(joined),
    }
}

/// `x | 0` (`ToInt32`).
fn to_int32(x: &JsPrim<'_>) -> i64 {
    let n = to_number(x);
    if !n.is_finite() {
        return 0;
    }
    let m = n.trunc().rem_euclid(4_294_967_296.0);
    let m = if m >= 2_147_483_648.0 {
        m - 4_294_967_296.0
    } else {
        m
    };
    js_exact_integer(m).unwrap_or(0)
}

/// `Buffer.from(text, "base64")`: both alphabets, stops at `=`, anything else skipped.
fn node_base64_decode(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'=' => break,
            b'-' => 62,
            b'_' => 63,
            c => match b64_value(c) {
                Some(v) => v,
                None => continue,
            },
        };
        acc = ((acc << 6) | v) & 0x00ff_ffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).unwrap_or(0));
        }
    }
    out
}

/// `new Set(array)` of strings; `None` when the value is not an array (`Array.isArray` false).
fn parse_keys(text: &str) -> Option<IndexSet<Key>> {
    struct Keys(IndexSet<Key>);
    impl<'de> Deserialize<'de> for Keys {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = Keys;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("an array")
                }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Keys, A::Error> {
                    let mut set = IndexSet::new();
                    while let Some(item) = seq.next_element::<LenientStr<'de>>()? {
                        // D50: a non-string entry is dropped.
                        if let Some(s) = item.get() {
                            set.insert(Key::from_text(s));
                        }
                    }
                    set.shrink_to_fit(); // no growth slack kept for the life of the state
                    Ok(Keys(set))
                }
            }
            d.deserialize_seq(V)
        }
    }
    serde_json::from_str::<Keys>(text).ok().map(|k| k.0)
}

/// `ko`: an object of `[o, r]`, bare numbers, or anything else (kept as text).
fn parse_ko(text: &str) -> IndexMap<Key, Ko> {
    let Ok(Entries(entries)) = serde_json::from_str::<Entries<'_, &RawValue>>(text) else {
        return IndexMap::new(); // D50: a non-object ko reads as {}
    };
    // `insert` keeps a repeated key in its first slot with the last value, as `JSON.parse` does.
    entries
        .into_iter()
        .map(|(k, v)| {
            let raw = v.get();
            let ko = if let Ok((o, r)) = serde_json::from_str::<(f64, f64)>(raw) {
                Ko::Pair {
                    o,
                    r,
                    quarter: None,
                }
            } else if let Ok(n) = serde_json::from_str::<f64>(raw) {
                Ko::Bare(n)
            } else {
                let text = serde_json::from_str::<serde_json::Value>(raw)
                    .ok()
                    .and_then(|mut v| {
                        crate::base::json::js_property_order(&mut v);
                        crate::base::json::to_js_json(&v).ok()
                    })
                    .unwrap_or_else(|| "null".to_owned());
                Ko::Raw(text.into())
            };
            (Key::from_text(&k), ko)
        })
        .collect()
}

/// `kq` onto the `ko` pairs it names. Anything else in it is dropped.
fn read_first_quarters(ko: &mut IndexMap<Key, Ko>, text: &str, near: &Range<i32>) {
    let Ok(Entries(entries)) = serde_json::from_str::<Entries<'_, LenientNumber>>(text) else {
        return;
    };
    for (key, n) in entries {
        if let Some(Ko::Pair { quarter, .. }) = ko.get_mut(&Key::from_text(&key)) {
            *quarter = n.0.and_then(|n| whole_quarter(n, near));
        }
    }
}

/// `q`. An entry that is not seven numbers, or names a quarter hour outside `near`, a model `u` does not
/// have, or a negative count, is dropped. So however long the text is, what is kept is at most one entry per
/// quarter hour in `near` and model.
fn parse_quarters(text: &str, near: &Range<i32>, models: usize) -> Quarters {
    let Ok(items) = serde_json::from_str::<Vec<&RawValue>>(text) else {
        return Quarters::new();
    };
    items
        .into_iter()
        .filter_map(|item| {
            let [quarter, model, i, o, cw, cr, r] =
                serde_json::from_str::<[f64; 7]>(item.get()).ok()?;
            let quarter = whole_quarter(quarter, near)?;
            let model = usize::try_from(js_exact_integer(model)?).ok()?;
            let counts = [i, o, cw, cr, r].iter().all(|n| n.is_finite() && *n >= 0.0);
            (model < models && counts).then_some(((quarter, model), Tokens { i, o, cw, cr, r }))
        })
        .collect()
}

/// A quarter hour read from the file: a whole number inside `near`.
fn whole_quarter(n: f64, near: &Range<i32>) -> Option<i32> {
    let quarter = i32::try_from(js_exact_integer(n)?).ok()?;
    near.contains(&quarter).then_some(quarter)
}

/// `u` as model → sums (D50: a non-object `u` is `{}`, a non-number count is 0).
fn parse_models(text: &str) -> Vec<(String, ModelTokens)> {
    #[derive(Deserialize, Default)]
    struct FileTokens<'a> {
        #[serde(borrow, default)]
        i: JsPrim<'a>,
        #[serde(borrow, default)]
        o: JsPrim<'a>,
        #[serde(borrow, default)]
        cw: JsPrim<'a>,
        #[serde(borrow, default)]
        cr: JsPrim<'a>,
        #[serde(borrow, default)]
        r: JsPrim<'a>,
    }
    let Ok(Entries(entries)) = serde_json::from_str::<Entries<'_, JsObj<FileTokens<'_>>>>(text)
    else {
        return Vec::new();
    };
    let mut out: Vec<(String, ModelTokens)> = Vec::with_capacity(entries.len());
    for (model, v) in entries {
        let n = |p: &JsPrim<'_>| p.as_num().unwrap_or(0.0);
        let m = v.get().map_or_else(ModelTokens::default, |t| ModelTokens {
            i: n(&t.i),
            o: n(&t.o),
            cw: n(&t.cw),
            cr: n(&t.cr),
            r: t.r.as_num(),
        });
        if let Some(slot) = out.iter_mut().find(|(k, _)| *k == model) {
            slot.1 = m; // a repeated key: first slot, last value
        } else {
            let at = js_insert_position(&out, &model);
            out.insert(at, (model.into_owned(), m));
        }
    }
    out
}

/// An object's entries in document order, keys borrowed where unescaped; not an object fails.
struct Entries<'a, V>(Vec<(Cow<'a, str>, V)>);

impl<'de: 'a, 'a, V: Deserialize<'de>> Deserialize<'de> for Entries<'a, V> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visit<'a, V>(std::marker::PhantomData<(&'a (), V)>);
        impl<'de: 'a, 'a, V: Deserialize<'de>> serde::de::Visitor<'de> for Visit<'a, V> {
            type Value = Entries<'a, V>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = map.next_entry::<LenientStr<'de>, V>()? {
                    if let Some(k) = k.0 {
                        out.push((k, v));
                    }
                }
                Ok(Entries(out))
            }
        }
        d.deserialize_map(Visit(std::marker::PhantomData))
    }
}

#[cfg(test)]
mod tests {
    /// A model name of megabytes, from any agent's log, is cut (on a character boundary), for a Claude line
    /// that grows too: one name must not make the whole upload too large.
    #[test]
    fn a_huge_model_name_is_cut() {
        use super::super::{Agent, Event, Kind, Timing, Tokens};
        use super::{MODEL_NAME_MAX, State, Zone};
        let huge = format!("m{}", "\u{e9}".repeat(1 << 20));
        for (agent, grown) in [(Agent::Claude, 9.0), (Agent::Muse, 2.0)] {
            let mut state = State::empty(Zone::named("UTC").unwrap());
            for o in [2.0, 9.0] {
                state.add_event(&Event {
                    ts: 1_798_804_800_000.0,
                    timing: Timing::Own,
                    agent,
                    session_id: "s".into(),
                    kind: Kind::Assistant,
                    id: "a".to_owned(),
                    model: Some(huge.as_str().into()),
                    tokens: Some(Tokens {
                        i: 1.0,
                        o,
                        cw: 0.0,
                        cr: 0.0,
                        r: 0.0,
                    }),
                });
            }
            let row = state.rows().next().unwrap();
            let [(name, sums)] = row.u.as_slice() else {
                panic!("one model, got {}", row.u.len());
            };
            assert_eq!(
                name.len(),
                MODEL_NAME_MAX - 1,
                "a whole number of characters"
            );
            assert!(huge.starts_with(name.as_str()));
            assert!((sums.o - grown).abs() < f64::EPSILON, "{agent:?}");
        }
    }

    /// NOM-319: on Windows the computer's zone comes from Windows itself, and every zone from the tz database
    /// bundled into the binary there (no zoneinfo folder), so day buckets match the computer's clock.
    #[cfg(windows)]
    mod windows_zone {
        use super::super::Zone;

        #[test]
        fn the_computers_zone_has_an_iana_name_the_database_knows() {
            let zone = Zone::system();
            assert!(Zone::named(zone.name()).is_some(), "{}", zone.name());
        }

        #[test]
        fn days_bucket_in_the_zones_local_day() {
            // 2026-07-01T22:30:00Z: still July 1 in UTC, already July 2 in Paris (UTC+2 in summer) and Tokyo.
            let ts = 1_782_945_000_000.0;
            let day = |name: &str| {
                let (day, minute) = Zone::named(name).unwrap().local(ts).unwrap();
                (day.to_string(), minute)
            };
            assert_eq!(day("UTC"), ("2026-07-01".to_owned(), 22 * 60 + 30));
            assert_eq!(day("Europe/Paris"), ("2026-07-02".to_owned(), 30));
            assert_eq!(day("Asia/Tokyo"), ("2026-07-02".to_owned(), 7 * 60 + 30));
        }
    }

    /// NOM-262: the computer's zone with `TZ` unset, over stand-in files (the seams' paths). Unix only: they
    /// read the system's zoneinfo folder.
    #[cfg(unix)]
    mod system_zone {
        use super::super::{Zone, ZoneFiles};
        use crate::base::fsx::testdir::TestDir;
        use jiff::Timestamp;

        const ZONEINFO: &str = "/usr/share/zoneinfo";

        fn zone(dir: &TestDir, localtime: &str, timezone: Option<&str>) -> String {
            let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
            if let Some(text) = timezone {
                std::fs::write(dir.path().join("timezone"), text).unwrap();
            }
            let files = ZoneFiles::from_env(&|name: &str| match name {
                "NOMO_TEST_LOCALTIME" => Some(path(localtime)),
                "NOMO_TEST_TIMEZONE_FILE" => Some(path("timezone")),
                _ => None,
            });
            Zone::system_with(
                &files,
                false,
                Timestamp::from_second(1_780_000_000).unwrap(),
            )
            .name()
            .to_owned()
        }

        /// A `TZif` v1 file with no transitions and one type, +09:00 "JST": the rules of Asia/Tokyo today in
        /// bytes no zoneinfo file has.
        fn fixed_plus_nine() -> Vec<u8> {
            let mut b = b"TZif".to_vec();
            b.extend([0u8; 16]);
            for count in [0u32, 0, 0, 0, 1, 4] {
                b.extend(count.to_be_bytes());
            }
            b.extend(32_400i32.to_be_bytes());
            b.extend([0, 0]);
            b.extend(b"JST\0");
            b
        }

        #[test]
        fn a_symlink_into_zoneinfo_is_named_after_its_target() {
            let dir = TestDir::new("zone-link");
            std::os::unix::fs::symlink(format!("{ZONEINFO}/Europe/Paris"), dir.path().join("lt"))
                .unwrap();
            assert_eq!(zone(&dir, "lt", None), "Europe/Paris");
        }

        #[test]
        fn a_regular_file_is_named_after_the_zoneinfo_file_with_its_bytes() {
            let dir = TestDir::new("zone-copy");
            for (name, want) in [
                ("Asia/Tokyo", "Asia/Tokyo"),
                ("Etc/UTC", "UTC"),
                ("America/New_York", "America/New_York"),
            ] {
                std::fs::copy(format!("{ZONEINFO}/{name}"), dir.path().join("lt")).unwrap();
                assert_eq!(zone(&dir, "lt", Some("Etc/UTC\n")), want, "{name}");
            }
        }

        #[test]
        fn etc_timezone_names_it_only_when_its_offsets_agree() {
            let dir = TestDir::new("zone-file");
            std::fs::write(dir.path().join("lt"), fixed_plus_nine()).unwrap();
            assert_eq!(zone(&dir, "lt", Some("Asia/Tokyo\n")), "Asia/Tokyo");
            assert_eq!(
                zone(&dir, "lt", Some("Europe/Paris\n")),
                "UTC",
                "a stale /etc/timezone"
            );
            assert_eq!(zone(&dir, "lt", Some("Not/AZone")), "UTC");
            assert_eq!(
                zone(&dir, "missing", Some("Asia/Tokyo")),
                "UTC",
                "no localtime to check it against"
            );
        }
    }
    use super::*;

    fn tokyo() -> Zone {
        Zone::named("Asia/Tokyo").unwrap()
    }

    fn utc() -> Zone {
        Zone::named("UTC").unwrap()
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "reads as the event's optional tokens at every call"
    )]
    fn tokens(i: f64, o: f64, cw: f64, cr: f64, r: f64) -> Option<Tokens> {
        Some(Tokens { i, o, cw, cr, r })
    }

    fn ev(
        ts: f64,
        agent: Agent,
        sid: &str,
        kind: Kind,
        id: &str,
        t: Option<Tokens>,
    ) -> Event<'static> {
        Event {
            ts,
            timing: Timing::Own,
            agent,
            session_id: Cow::Owned(sid.to_owned()),
            kind,
            id: id.to_owned(),
            model: Some(Cow::Borrowed("m")),
            tokens: t,
        }
    }

    #[test]
    fn h12_is_the_base64_prefix_of_sha1() {
        let mut out = String::new();
        Key::Hash(h12("abc")).push_json(&mut out);
        assert_eq!(out, "\"qZk+NkcGgWq6\"");
        assert_eq!(Key::from_text("qZk+NkcGgWq6"), Key::Hash(h12("abc")));
        assert_eq!(Key::from_text("x"), Key::Other("x".into()));
        assert_eq!(
            Key::from_text("qZk+NkcGgWq!"),
            Key::Other("qZk+NkcGgWq!".into())
        );
    }

    #[test]
    fn days_are_local_and_slots_msb_first() {
        let mut st = State::empty(tokyo());
        // 2026-01-01T14:59Z is 23:59 in Tokyo; 15:01Z is 00:01 the next day.
        let t0 = 1_767_279_540_000.0;
        assert!(st.add_event(&ev(t0, Agent::Claude, "s", Kind::Turn, "a", None)));
        assert!(st.add_event(&ev(
            t0 + 120_000.0,
            Agent::Claude,
            "s",
            Kind::Turn,
            "b",
            None
        )));
        let rows: Vec<_> = st.rows().collect();
        assert_eq!(rows[0].d, "2026-01-01");
        assert_eq!(rows[0].bits[35], 0x01);
        assert_eq!(rows[1].d, "2026-01-02");
        assert_eq!(rows[1].bits[0], 0x80);
        assert!(
            !st.add_event(&ev(t0, Agent::Claude, "s", Kind::Turn, "a", None)),
            "duplicate"
        );
        assert!(
            !st.add_event(&ev(9e15, Agent::Claude, "s", Kind::Turn, "z", None)),
            "past Date's range"
        );
    }

    #[test]
    fn a_claude_id_grows_across_midnight_once() {
        let mut st = State::empty(tokyo());
        let t0 = 1_767_279_540_000.0;
        let cc = |ts: f64, o: f64, r: f64| {
            ev(
                ts,
                Agent::Claude,
                "s",
                Kind::Assistant,
                "cc:m:r",
                tokens(1.0, o, 0.0, 0.0, r),
            )
        };
        assert!(st.add_event(&cc(t0, 10.0, 0.0)));
        // the next line of the same message lands after midnight: it grows the first day's row
        assert!(st.add_event(&cc(t0 + 120_000.0, 25.0, 5.0)));
        assert_eq!(st.len(), 1);
        let row = st.rows().next().unwrap();
        assert_eq!(
            row.u[0].1,
            ModelTokens {
                i: 1.0,
                o: 25.0,
                cw: 0.0,
                cr: 0.0,
                r: Some(5.0)
            }
        );
        let cx = |o: f64| {
            ev(
                t0,
                Agent::Codex,
                "s",
                Kind::Assistant,
                "cx",
                tokens(1.0, o, 0.0, 0.0, 0.0),
            )
        };
        assert!(st.add_event(&cx(1.0)));
        assert!(
            !st.add_event(&cx(9.0)),
            "a repeated codex id is a plain duplicate"
        );
    }

    #[test]
    fn freeze_bounds_the_state() {
        let mut st = State::empty(utc());
        let now = 1_796_000_000_000.0;
        for (n, age) in [1.0, 50.0, 500.0].into_iter().enumerate() {
            let id = format!("e{n}");
            st.add_event(&ev(
                now - age * DAY_MS,
                Agent::Claude,
                "s",
                Kind::Turn,
                &id,
                None,
            ));
        }
        st.freeze(now);
        let rows: Vec<_> = st.rows().collect();
        assert_eq!(rows.len(), 2, "past 400 days deleted");
        assert!(rows[0].hot.is_some());
        assert!(rows[1].hot.is_none(), "past 40 days frozen");
        let late = ev(
            now - 50.0 * DAY_MS,
            Agent::Claude,
            "s",
            Kind::Turn,
            "late",
            None,
        );
        assert!(!st.add_event(&late), "a frozen day accepts nothing more");
        assert!(std::mem::size_of::<Key>() <= 24);
    }

    #[test]
    fn the_file_round_trips_and_odd_shapes_are_tolerated() {
        let text = r#"{"v":1,"lastUpload":5,"lastHash":"h","lastPairing":"p","lastVersion":"2.5.4","tz":"Asia/Tokyo","days":[{"d":"2026-01-01","a":"grokbot","s":1,"t":2,"b":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAB","u":{"7":{"i":0,"o":0,"cw":0,"cr":0},"m":{"i":1,"o":2,"cw":0,"cr":0,"r":3}},"k":["qZk+NkcGgWq6","x"],"ss":[],"ko":{"qZk+NkcGgWq6":[1,2],"x":12,"y":"s"}}]}"#;
        let st = State::parse(text, utc());
        assert_eq!(st.serialize(), text);
        for bad in ["", "[]", "{\"days\":5}", "{\"days\":[null]}"] {
            assert!(State::parse(bad, tokyo()).is_empty(), "{bad}");
        }
        let st = State::parse(
            r#"{"tz":"Not/AZone","days":[{"d":1,"a":"x"},5,{"d":"2026-01-01","a":"claude","s":"7","t":true,"b":"__8=garbage"}]}"#,
            tokyo(),
        );
        assert_eq!(st.tz.name(), "Asia/Tokyo");
        let row = st.rows().next().unwrap();
        assert_eq!(
            (row.s, row.t, row.bits[0], row.bits[1], row.hot.is_none()),
            (7, 1, 0xff, 0xff, true)
        );
    }

    #[test]
    fn payload_sorts_trims_and_hashes() {
        let mut st = State::empty(utc());
        let ts = DAY_MS * 20_000.0;
        st.add_event(&ev(
            ts,
            Agent::Codex,
            "",
            Kind::Assistant,
            "b",
            tokens(1.0, 2.0, 3.0, 4.0, 0.0),
        ));
        st.add_event(&ev(ts, Agent::Claude, "", Kind::Turn, "a", None));
        let p = st.build_payload(7.0, Some("m-id"));
        assert_eq!(
            p.text,
            r#"{"v":1,"gen":7,"tz":"UTC","days":[{"d":"2024-10-04","a":"claude","s":0,"t":1,"b":"gAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","u":[]},{"d":"2024-10-04","a":"codex","s":0,"t":0,"b":"gAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","u":[{"m":"m","i":1,"o":2,"cw":3,"cr":4}],"q":[[1920000,0,1,2,3,4,0]]}],"mid":"m-id"}"#
        );
        let start = p.text.find("\"days\":").unwrap() + 7;
        let end = p.text.find(",\"mid\"").unwrap();
        assert_eq!(
            p.hash,
            crate::crypto::hex(&Sha1::digest(&p.text.as_bytes()[start..end]))
        );
    }

    /// Muse Code's rows travel in `more`, which an app before 2.5.10 ignores: its `days`, and the hash of a
    /// computer without Muse Code, are what they were.
    #[test]
    fn muse_rows_travel_apart_from_days() {
        let ts = DAY_MS * 20_000.0;
        let t = || tokens(1.0, 2.0, 0.0, 4.0, 3.0);
        let mut st = State::empty(utc());
        st.add_event(&ev(ts, Agent::Codex, "", Kind::Assistant, "b", t()));
        let before = st.build_payload(7.0, Some("m-id"));
        assert!(!before.text.contains("more"));
        st.add_event(&ev(ts, Agent::Muse, "s", Kind::Assistant, "c", t()));
        let p = st.build_payload(7.0, Some("m-id"));
        let more = r#","more":[{"d":"2024-10-04","a":"muse","s":1,"t":0,"b":"gAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","u":[{"m":"m","i":1,"o":2,"cw":0,"cr":4,"r":3}],"q":[[1920000,0,1,2,0,4,3]]}]"#;
        assert_eq!(p.text.replace(more, ""), before.text);
        assert_ne!(p.text, before.text);
        assert_ne!(p.hash, before.hash, "a change in `more` is sent");

        let mut only = State::empty(utc());
        only.add_event(&ev(ts, Agent::Muse, "s", Kind::Turn, "c", None));
        let text = only.build_payload(7.0, None).text;
        assert!(text.contains(r#""days":[],"more":[{"#), "{text}");
    }

    /// `(quarter, model position, tokens)` of a state's only row.
    fn quarters(st: &State) -> Vec<(i32, usize, Tokens)> {
        assert_eq!(st.len(), 1);
        let hot = st.rows().next().unwrap().hot.as_ref().unwrap();
        hot.q.iter().map(|((q, m), t)| (*q, *m, *t)).collect()
    }

    /// The first UTC quarter hour of 2024-10-04, [`DAY`]'s.
    const Q0: i32 = 1_920_000;
    const DAY: f64 = DAY_MS * 20_000.0;

    fn claude(ts: f64, id: &str, t: Option<Tokens>) -> Event<'static> {
        ev(ts, Agent::Claude, "s", Kind::Assistant, id, t)
    }

    #[test]
    fn a_reply_that_grows_counts_in_its_first_lines_quarter_even_across_a_restart() {
        let first = claude(DAY + 899_999.0, "cc:m:r", tokens(5.0, 10.0, 1.0, 2.0, 0.0));
        let later = claude(DAY + 960_000.0, "cc:m:r", tokens(5.0, 25.0, 1.0, 2.0, 4.0));
        let want = vec![(
            Q0,
            0,
            Tokens {
                i: 5.0,
                o: 25.0,
                cw: 1.0,
                cr: 2.0,
                r: 4.0,
            },
        )];
        let mut one_scan = State::empty(utc());
        assert!(one_scan.add_event(&first));
        let mut two_scans = one_scan.clone();
        assert!(one_scan.add_event(&later));
        assert_eq!(quarters(&one_scan), want);

        // A checkpoint in the middle of a scan leaves the old ones out as `freeze` does.
        let mut long_after = two_scans.clone();
        long_after.scan_started(DAY + 4.0 * 3_600_000.0);
        assert!(!long_after.serialize().contains("\"kq\""));
        long_after.scan_started(DAY + 900_000.0);
        assert!(long_after.serialize().contains("\"kq\""));

        two_scans.freeze(DAY + 900_000.0);
        let text = two_scans.serialize();
        assert!(text.contains("\"kq\":{"), "{text}");
        let mut two_scans = State::parse(&text, utc());
        assert_eq!(two_scans.serialize(), text);
        assert!(two_scans.add_event(&later));
        assert_eq!(quarters(&two_scans), want);
        assert!(two_scans.rows().all(Row::quarters_add_up));

        // Hours on, where the reply began is forgotten; its numbers are not.
        two_scans.freeze(DAY + 4.0 * 3_600_000.0);
        assert!(!two_scans.serialize().contains("\"kq\""));
        assert_eq!(quarters(&two_scans), want);
        assert!(!two_scans.add_event(&later), "still the same reply");
    }

    /// A row an older engine wrote has a baseline and no quarter: what grows now counts now.
    #[test]
    fn growth_of_a_reply_with_no_known_quarter_counts_in_its_own() {
        let mut old = State::empty(utc());
        old.add_event(&claude(DAY, "cc:m:r", tokens(5.0, 10.0, 0.0, 0.0, 0.0)));
        let old = old.without_quarters().serialize();
        let mut st = State::parse(&old, utc());
        let later = DAY + 900_000.0;
        st.add_event(&claude(later, "cc:m:r", tokens(5.0, 12.0, 0.0, 0.0, 0.0)));
        let grown = Tokens {
            o: 2.0,
            ..Tokens::default()
        };
        assert_eq!(quarters(&st), [(Q0 + 1, 0, grown)]);
        assert!(!st.rows().all(Row::quarters_add_up), "an incomplete day");
        let row = st.rows().next().unwrap();
        assert_eq!((row.u[0].1.i, row.u[0].1.o), (5.0, 12.0));
    }

    #[test]
    fn a_guessed_time_counts_in_its_day_and_in_no_quarter() {
        let mut st = State::empty(utc());
        let mut guessed = claude(DAY, "a", tokens(7.0, 0.0, 0.0, 0.0, 0.0));
        guessed.timing = Timing::Guessed;
        guessed.agent = Agent::Codex;
        assert!(st.add_event(&guessed));
        assert_eq!(quarters(&st).len(), 0);
        assert_eq!(st.rows().next().unwrap().u[0].1.i, 7.0);
        assert!(!st.rows().all(Row::quarters_add_up));
        assert!(!st.build_payload(0.0, None).text.contains("\"q\""));
    }

    /// A model named like an array index goes before the others (a JavaScript object's order), so the
    /// positions the quarter hours hold move with it.
    #[test]
    fn a_model_inserted_first_moves_the_quarters_of_the_rest() {
        let mut st = State::empty(utc());
        for (n, model) in ["m", "7", "3", "m"].into_iter().enumerate() {
            let mut e = claude(DAY, &format!("e{n}"), tokens(1.0, 0.0, 0.0, 0.0, 0.0));
            e.model = Some(Cow::Borrowed(model));
            st.add_event(&e);
        }
        let row = st.rows().next().unwrap();
        let names: Vec<&str> = row.u.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(names, ["3", "7", "m"]);
        assert!(row.quarters_add_up(), "{row:?}");
        let i: Vec<f64> = quarters(&st).iter().map(|(_, _, t)| t.i).collect();
        assert_eq!(i, [1.0, 1.0, 2.0]);
    }

    #[test]
    fn freezing_a_day_drops_its_quarters_and_nothing_else() {
        let mut st = State::empty(utc());
        st.add_event(&claude(DAY, "a", tokens(1.0, 2.0, 0.0, 0.0, 0.0)));
        st.freeze(DAY + 39.0 * DAY_MS);
        assert_eq!(quarters(&st).len(), 1);
        st.freeze(DAY + 42.0 * DAY_MS);
        let row = st.rows().next().unwrap();
        assert!(row.hot.is_none());
        assert_eq!(row.u[0].1.o, 2.0);
        assert!(!st.serialize().contains("\"q\""));
    }

    #[test]
    fn broken_quarters_in_the_file_are_dropped_one_by_one() {
        let file = |extra: &str| {
            format!(
                r#"{{"v":1,"tz":"UTC","days":[{{"d":"2024-10-04","a":"claude","s":0,"t":0,"b":"","u":{{"m":{{"i":1,"o":0,"cw":0,"cr":0}}}},"k":["a"],"ss":[],"ko":{{"a":[0,0]}}{extra}}}]}}"#
            )
        };
        let good = "[1920001,0,1,0,0,0,0]";
        for bad in [
            "5",
            "[]",
            "null",
            "\"x\"",
            "[1920001,0,1,0,0,0]",
            "[1920001,0,1,0,0,0,0,0]",
            "[1920001,1,1,0,0,0,0]",
            "[1920001,-1,1,0,0,0,0]",
            "[1920001.5,0,1,0,0,0,0]",
            "[1920001,0,-1,0,0,0,0]",
            "[1920001,0,\"1\",0,0,0,0]",
            "[1,0,1,0,0,0,0]",
            "[9e99,0,1,0,0,0,0]",
        ] {
            let st = State::parse(&file(&format!(r#","q":[{bad},{good}]"#)), utc());
            assert_eq!(quarters(&st).len(), 1, "{bad}");
            assert_eq!(quarters(&st)[0].0, Q0 + 1, "{bad}");
        }
        for whole in [
            r#","q":5"#,
            r#","q":{}"#,
            r#","q":null"#,
            r#","kq":[]"#,
            r#","kq":{"a":1,"b":1920000}"#,
        ] {
            let st = State::parse(&file(whole), utc());
            assert!(quarters(&st).is_empty(), "{whole}");
            assert!(!st.serialize().contains("\"kq\""), "{whole}");
        }
    }

    #[test]
    fn the_relays_hint_is_kept_in_the_file_within_its_bounds() {
        let mut st = State::empty(utc());
        assert!(!st.serialize().contains("nextUploadSec"));
        st.next_upload_sec = 3600.0;
        let text = st.serialize();
        assert!(text.contains(r#","nextUploadSec":3600,"#), "{text}");
        let read = |text: &str| State::parse(text, utc()).next_upload_sec;
        assert_eq!(read(&text), 3600.0);
        assert_eq!(read(&text.replace("3600", "1")), 3600.0);
        assert_eq!(read(&text.replace("3600", "\"x\"")), UPLOAD_EVERY_SEC);
    }

    /// `days` days up to [`DAY`] of `agents` agents with four models each; the newest 40 with every quarter
    /// hour of every model used, `n` in every count.
    fn history(days: i32, agents: &[Agent], n: f64) -> State {
        let mut st = State::empty(utc());
        let count = Tokens {
            i: n,
            o: n,
            cw: n,
            cr: n,
            r: n,
        };
        for back in (0..days).rev() {
            let (day, _) = utc().local(DAY - f64::from(back) * DAY_MS).unwrap();
            let d = day.to_string();
            let first = Q0 - back * QUARTERS_PER_DAY;
            for agent in agents {
                let models = ["model-a", "model-b", "model-c", "model-d"].map(|m| {
                    let sum = ModelTokens {
                        i: n * 96.0,
                        o: n * 96.0,
                        cw: n * 96.0,
                        cr: n * 96.0,
                        r: Some(n * 96.0),
                    };
                    (m.to_owned(), sum)
                });
                let q: Quarters = (first..first + QUARTERS_PER_DAY)
                    .flat_map(|quarter| (0..4).map(move |m| ((quarter, m), count)))
                    .collect();
                let hot = (back < 40).then(|| {
                    Box::new(Hot {
                        q,
                        ..Hot::default()
                    })
                });
                st.rows.insert(
                    row_key(&d, agent.as_str()),
                    Row {
                        d: d.clone(),
                        a: agent.as_str().to_owned(),
                        s: 9,
                        t: 99,
                        bits: [0xff; BITS_LEN],
                        u: models.to_vec(),
                        hot,
                    },
                );
            }
        }
        st
    }

    /// The payload's days, oldest first, and the text length of each one's `q`.
    fn sent_days(p: &Payload) -> Vec<(String, usize)> {
        let v: serde_json::Value = serde_json::from_str(&p.text).unwrap();
        let days = v["days"].as_array().unwrap();
        assert!(serde_json::to_string(days).unwrap().len() <= MAX_PAYLOAD_CHARS);
        days.iter()
            .map(|day| {
                let q = day.get("q").map_or(0, |q| q.to_string().len());
                (day["d"].as_str().unwrap().to_owned(), q)
            })
            .collect()
    }

    /// Five agents, 400 days, every quarter hour of the last 40 in use with large numbers: the newest
    /// quarter hours get their share, and only old days make room for it.
    #[test]
    fn the_worst_case_keeps_recent_quarters_and_drops_old_days() {
        let agents = [
            Agent::Claude,
            Agent::Codex,
            Agent::Opencode,
            Agent::Devin,
            Agent::Antigravity,
        ];
        let st = history(400, &agents, 98_765_432.0);
        let p = st.build_payload(0.0, None);
        let days = sent_days(&p);
        assert!(
            days.len() > 5 * 40 && days.len() < 5 * 400,
            "{}",
            days.len()
        );
        assert_eq!(days.last().unwrap().0, "2024-10-04");
        let with = days.iter().rev().take_while(|(_, q)| *q > 0).count();
        assert!(with > 5, "more than the newest day: {with}");
        assert!(days.iter().rev().skip(with).all(|(_, q)| *q == 0));
        let chars: usize = days.iter().map(|(_, q)| q + 5).sum::<usize>() - 5 * (days.len() - with);
        assert!(chars <= QUARTERS_SHARE_CHARS, "{chars}");
        assert!(chars > QUARTERS_SHARE_CHARS * 9 / 10, "{chars}");
        assert_eq!(p, st.build_payload(0.0, None), "the same text again");
    }

    /// One agent for a year with full recent days: everything fits, so nothing is left out.
    #[test]
    fn a_usual_history_keeps_every_quarter_of_forty_days() {
        // About 12 KB of quarter hours a day at these sizes: past the share alone, inside the room the days leave.
        let st = history(300, &[Agent::Claude], 432.0);
        let days = sent_days(&st.build_payload(0.0, None));
        assert_eq!(days.len(), 300);
        assert_eq!(days.iter().filter(|(_, q)| *q > 0).count(), 40);
        assert!(days.iter().map(|(_, q)| q).sum::<usize>() > QUARTERS_SHARE_CHARS);
    }
}
