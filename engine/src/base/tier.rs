//! The pairing's tier marker, the shared gone-strike counter, the revoke teardown, and the local
//! `no-hold` / `no-outbox` switches (`shared.ts:199-302`, `:525-548`, `:2496-2554`).

use std::path::Path;

use super::clock::UnixMillis;
use super::config::PairingId;
use super::fsx;
use super::json::{LenientNumber, LenientStr, from_object_text, to_js_json};
use super::jsstr::js_to_number;
use super::paths::StatePaths;

/// How long one "not Pro" answer counts; the presence loop refreshes it every minute (`FREE_MODE_TTL_MS`).
pub const FREE_MODE_TTL_MS: u32 = 15 * 60_000;
/// Consecutive 404/410 answers before the local pairing is torn down (`GONE_STRIKE_LIMIT`). Two, so a
/// single transient or racing 404 never deletes a healthy pairing.
pub const GONE_STRIKE_LIMIT: u32 = 2;
/// These marker files hold a short number; anything larger is not ours.
const MARKER_READ_LIMIT: usize = 64;

/// Is this pairing in free mode for SENDING? True while the marker holds an epoch-ms stamp younger than
/// the TTL. Absent, unreadable, malformed or future-dated reads as Pro: sending fails OPEN.
pub fn is_free_mode(paths: &StatePaths, now: UnixMillis) -> bool {
    let Ok(text) = fsx::read_limited(&paths.free_mode(), MARKER_READ_LIMIT) else {
        return false;
    };
    let at = js_to_number(&text);
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far below 2^53, as in JavaScript"
    )]
    let age = now.0 as f64 - at;
    at.is_finite() && at > 0.0 && age >= 0.0 && age < f64::from(FREE_MODE_TTL_MS)
}

/// The LAN gate (audit M1): blocked while ANY free-mode marker exists, fresh, expired or malformed, and on
/// a stat error other than "no such file". LAN traffic never reaches the server, so an aged-out "free"
/// must not re-open the listener; only a real Pro answer (which deletes the marker) does.
pub fn lan_blocked_by_free_mode(paths: &StatePaths) -> bool {
    match std::fs::metadata(paths.free_mode()) {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Write the marker (now). The file keeps the umask default mode, as TypeScript wrote it (plan 5.1).
pub fn mark_free_mode(paths: &StatePaths, now: UnixMillis) {
    let _ = fsx::atomic_write(&paths.free_mode(), now.0.to_string().as_bytes(), None);
}

pub fn clear_free_mode(paths: &StatePaths) {
    fsx::remove_if_present(&paths.free_mode());
}

/// The server's one "not Pro" signal: a 403 whose body says `entitlement suspended`.
pub fn is_not_pro_response(status: u16, body: &str) -> bool {
    status == 403 && body.contains("entitlement suspended")
}

/// What a session-route response says about the tier (`applyTierFromResponse`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierSignal {
    /// A 2xx: the server accepted a Pro-only write; the marker is cleared (re-opening the LAN gate).
    Pro,
    /// A 403 `entitlement suspended`: mark free mode.
    NotPro,
    /// Anything else (409 pending, 429, 5xx, other 403s) says nothing about the tier.
    Unknown,
}

/// Classify a response. The body is needed only for a 403, so it is read only then.
pub fn tier_signal(status: u16, body_if_403: impl FnOnce() -> Option<String>) -> TierSignal {
    if (200..300).contains(&status) {
        TierSignal::Pro
    } else if status == 403 && body_if_403().is_some_and(|b| is_not_pro_response(status, &b)) {
        TierSignal::NotPro
    } else {
        TierSignal::Unknown
    }
}

/// Apply a [`TierSignal`] to the marker.
pub fn apply_tier(paths: &StatePaths, signal: TierSignal, now: UnixMillis) {
    match signal {
        TierSignal::Pro => clear_free_mode(paths),
        TierSignal::NotPro => mark_free_mode(paths, now),
        TierSignal::Unknown => {}
    }
}

/// The strike file's shape since NOM-241: `{"pairingId":<id>,"n":<count>}`.
#[derive(serde::Deserialize)]
struct StrikeFile<'a> {
    #[serde(rename = "pairingId", borrow, default)]
    pairing_id: LenientStr<'a>,
    #[serde(default)]
    n: LenientNumber,
}

#[derive(serde::Serialize)]
struct StrikeFileOut<'a> {
    #[serde(rename = "pairingId")]
    pairing_id: &'a str,
    n: u32,
}

/// The consecutive-gone count FOR `pairing_id` (NOM-241): a strike belongs to the pairing its gone
/// request was sent with. A file naming another pairing, a pre-2.5.4 bare count, `pairingId: null`, or a
/// missing / unparseable / non-positive-integer `n` reads as 0, so a stale or corrupt marker restarts the
/// count rather than ever tearing a pairing down early.
pub fn read_gone_strikes(paths: &StatePaths, pairing_id: &PairingId) -> u32 {
    let Ok(text) = fsx::read_limited(&paths.gone_strikes(), MARKER_READ_LIMIT) else {
        return 0;
    };
    let mut scratch = None;
    let Some(file) = from_object_text::<StrikeFile<'_>>(&text, &mut scratch) else {
        return 0;
    };
    if file.pairing_id.get() != Some(pairing_id.as_str()) {
        return 0;
    }
    // `Number.isInteger(n) && n > 0`.
    match file.n.0 {
        Some(n) if n.fract() == 0.0 && n > 0.0 => {
            if n >= f64::from(u32::MAX) {
                u32::MAX
            } else {
                n_to_u32(n)
            }
        }
        _ => 0,
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "callers pass a whole number in 1..u32::MAX"
)]
fn n_to_u32(n: f64) -> u32 {
    n as u32
}

/// Any delivered event or non-gone status, from either poster, breaks the streak.
pub fn reset_gone_strikes(paths: &StatePaths) {
    fsx::remove_if_present(&paths.gone_strikes());
}

/// Record one 404/410 for a request sent with `pairing_id` and return that pairing's new count; the
/// caller tears down at [`GONE_STRIKE_LIMIT`]. A file left by another pairing counts as 0, so this writes
/// 1 over it. Written 0600 (NOM-241).
///
/// ONLY THE CURRENT PAIRING'S STRIKES PERSIST (D39). Gone answers arrive from several processes at once (a
/// hook, the courier's parallel uploads, the helper's sweep), and the teardown that the second strike
/// triggers removes `config.json` and then this file. A gone answer that lands after that teardown used to
/// write the file back for a pairing that no longer exists, where `status` and the next pairing saw it. So:
/// - no strike is recorded unless `config.json` still names `pairing_id` (0 is returned: never a teardown);
/// - after the write, `config.json` is checked again; if the teardown claimed it meanwhile, the strike just
///   written is removed again (only while the file still names this pairing).
///
/// That ordering closes the race without a lock: the teardown renames `config.json` away BEFORE it removes
/// this file, so either it runs after our re-check (and removes our write itself) or our re-check sees the
/// config gone (and we remove it). Two posters striking at once may still lose an increment; that only
/// delays a teardown by one event.
pub fn record_gone_strike(paths: &StatePaths, pairing_id: &PairingId) -> u32 {
    if !config_names(paths, pairing_id) {
        return 0;
    }
    let next = read_gone_strikes(paths, pairing_id).saturating_add(1);
    if let Ok(text) = to_js_json(&StrikeFileOut {
        pairing_id: pairing_id.as_str(),
        n: next,
    }) {
        let _ = fsx::atomic_write(
            &paths.gone_strikes(),
            text.as_bytes(),
            Some(fsx::MODE_OWNER_ONLY),
        );
    }
    if !config_names(paths, pairing_id) && read_gone_strikes(paths, pairing_id) > 0 {
        fsx::remove_if_present(&paths.gone_strikes());
    }
    next
}

/// Does the config file at `path` (completed or pending) name `pairing_id`? Only its `pairingId` is read.
fn config_file_names(path: &Path, pairing_id: &PairingId) -> bool {
    fsx::read_limited(path, CONFIG_CLAIM_READ_LIMIT).is_ok_and(|text| {
        #[derive(serde::Deserialize)]
        struct Owner<'a> {
            #[serde(rename = "pairingId", borrow, default)]
            pairing_id: LenientStr<'a>,
        }
        let mut scratch = None;
        from_object_text::<Owner<'_>>(&text, &mut scratch)
            .is_some_and(|o| o.pairing_id.get() == Some(pairing_id.as_str()))
    })
}

/// Does `config.json` still name `pairing_id`?
fn config_names(paths: &StatePaths, pairing_id: &PairingId) -> bool {
    config_file_names(&paths.config(), pairing_id)
}

/// Per-process sequence for the claim name, so two teardowns in one process never share a temp.
static CLAIM_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The revoke teardown (`removeRevokedConfig`, NOM-241): `config.json` is CLAIMED with one atomic rename
/// to a private `config.json.<pid>.<n>.tmp` (every reader skips `.tmp`) and only that claimed copy is read.
/// When it belongs to `pairing_id` (the pairing that collected the strikes) it is deleted with last-send,
/// gone-strikes and free-mode, and the result is true. Anything else (a re-pair landed in between, an
/// unreadable file) is put back with `link()`, which never overwrites a config written meanwhile, and
/// nothing is deleted. No config: false.
pub fn remove_revoked_config(paths: &StatePaths, pairing_id: &PairingId) -> bool {
    let config = paths.config();
    let mut claim_name = config.clone().into_os_string();
    claim_name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        CLAIM_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let claimed = std::path::PathBuf::from(claim_name);
    if std::fs::rename(&config, &claimed).is_err() {
        return false;
    }
    let owner_matches = config_file_names(&claimed, pairing_id);
    if !owner_matches {
        // EEXIST: a newer config is already in place, and it wins.
        let _ = std::fs::hard_link(&claimed, &config);
        fsx::remove_if_present(&claimed);
        return false;
    }
    for path in [
        claimed,
        paths.last_send(),
        paths.gone_strikes(),
        paths.free_mode(),
    ] {
        fsx::remove_if_present(&path);
    }
    true
}

/// A config is a few hundred bytes; the claimed copy is read with the config reader's own bound.
const CONFIG_CLAIM_READ_LIMIT: usize = 64 * 1024;

/// This computer's remote-approvals switch, as it goes on the wire in `x-cc-approvals`. The worker
/// accepts ONLY the exact lowercase `on` and `off` and silently ignores anything else, hence an enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approvals {
    On,
    Off,
}

impl Approvals {
    pub const fn header_value(self) -> &'static str {
        match self {
            Approvals::On => "on",
            Approvals::Off => "off",
        }
    }
}

/// `no-hold` exists → off, else on (`localApprovalsState`).
pub fn local_approvals(paths: &StatePaths) -> Approvals {
    if fsx::flag_exists(&paths.no_hold()) {
        Approvals::Off
    } else {
        Approvals::On
    }
}

/// The outbox kill switch: the zero-byte `no-outbox` flag (the `NOMO_OUTBOX` env half lives with the
/// routing decision).
pub fn outbox_killed(paths: &StatePaths) -> bool {
    fsx::flag_exists(&paths.no_outbox())
}

/// `<dir of config>/free-mode` (`freeModePathBeside`), for code holding a config path rather than a root.
pub fn free_mode_beside(config_path: &Path) -> std::path::PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join("free-mode")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    #[test]
    fn free_mode_ttl_fails_open() {
        let dir = TestDir::new("tier");
        let paths = StatePaths::at(dir.path());
        let now = UnixMillis(10_000_000);
        assert!(!is_free_mode(&paths, now));
        assert!(!lan_blocked_by_free_mode(&paths));
        mark_free_mode(&paths, UnixMillis(now.0 - 1000));
        assert!(is_free_mode(&paths, now));
        assert!(
            !is_free_mode(&paths, UnixMillis(now.0 + i64::from(FREE_MODE_TTL_MS))),
            "expired"
        );
        assert!(
            lan_blocked_by_free_mode(&paths),
            "the LAN gate is sticky on existence"
        );
        for junk in ["", "abc", "-5", "99999999999999"] {
            std::fs::write(paths.free_mode(), junk).unwrap();
            assert!(!is_free_mode(&paths, now), "{junk:?}");
        }
        std::fs::write(paths.free_mode(), " 9999000\n").unwrap();
        assert!(is_free_mode(&paths, now));
        clear_free_mode(&paths);
        assert!(!lan_blocked_by_free_mode(&paths));
    }

    #[test]
    fn tier_signals() {
        assert_eq!(tier_signal(204, || None), TierSignal::Pro);
        assert_eq!(
            tier_signal(403, || Some("{\"error\":\"entitlement suspended\"}".into())),
            TierSignal::NotPro
        );
        assert_eq!(
            tier_signal(403, || Some("forbidden".into())),
            TierSignal::Unknown
        );
        let mut read = false;
        assert_eq!(
            tier_signal(409, || {
                read = true;
                None
            }),
            TierSignal::Unknown
        );
        assert!(!read, "the body is read only for a 403");
    }

    #[test]
    fn gone_strikes_belong_to_one_pairing_and_teardown_claims_first() {
        let dir = TestDir::new("strikes");
        let paths = StatePaths::at(dir.path());
        let a = PairingId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let b = PairingId::parse("fedcba9876543210fedcba9876543210").unwrap();
        let config_for = |id: &PairingId| {
            std::fs::write(
                paths.config(),
                format!(r#"{{"pairingId":"{}"}}"#, id.as_str()),
            )
            .unwrap();
        };
        // D39: no config naming the pairing, no strike (a torn-down pairing's late answer).
        assert_eq!(record_gone_strike(&paths, &a), 0);
        assert!(!paths.gone_strikes().exists());
        config_for(&a);
        assert_eq!(read_gone_strikes(&paths, &a), 0);
        assert_eq!(record_gone_strike(&paths, &a), 1);
        assert_eq!(
            std::fs::read_to_string(paths.gone_strikes()).unwrap(),
            r#"{"pairingId":"0123456789abcdef0123456789abcdef","n":1}"#
        );
        assert_eq!(record_gone_strike(&paths, &a), 2);
        assert_eq!(
            read_gone_strikes(&paths, &b),
            0,
            "another pairing's strikes"
        );
        assert_eq!(
            record_gone_strike(&paths, &b),
            0,
            "b is not the current pairing"
        );
        config_for(&b);
        assert_eq!(record_gone_strike(&paths, &b), 1, "written over");
        std::fs::remove_file(paths.config()).unwrap();
        for junk in [
            "1",
            "x",
            r#"{"pairingId":null,"n":3}"#,
            r#"{"pairingId":"0123456789abcdef0123456789abcdef","n":1.5}"#,
            r#"{"pairingId":"0123456789abcdef0123456789abcdef","n":0}"#,
        ] {
            std::fs::write(paths.gone_strikes(), junk).unwrap();
            assert_eq!(read_gone_strikes(&paths, &a), 0, "{junk}");
        }
        reset_gone_strikes(&paths);
        assert_eq!(read_gone_strikes(&paths, &a), 0);

        // Teardown of A while B's config is on disk: B survives, nothing else goes.
        let b_config = r#"{"pairingId":"fedcba9876543210fedcba9876543210"}"#;
        std::fs::write(paths.config(), b_config).unwrap();
        std::fs::write(paths.last_send(), "1").unwrap();
        assert!(!remove_revoked_config(&paths, &a));
        assert_eq!(std::fs::read_to_string(paths.config()).unwrap(), b_config);
        assert!(paths.last_send().exists());
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            2,
            "no claim file left"
        );
        // Teardown of B: config and the file set go.
        for p in [paths.gone_strikes(), paths.free_mode()] {
            std::fs::write(p, "x").unwrap();
        }
        assert!(remove_revoked_config(&paths, &b));
        assert!(
            !paths.config().exists()
                && !paths.free_mode().exists()
                && !paths.gone_strikes().exists()
                && !paths.last_send().exists()
        );
        assert!(!remove_revoked_config(&paths, &b), "no config");
    }

    #[test]
    fn approvals_switch() {
        let dir = TestDir::new("approvals");
        let paths = StatePaths::at(dir.path());
        assert_eq!(local_approvals(&paths).header_value(), "on");
        std::fs::write(paths.no_hold(), "").unwrap();
        assert_eq!(local_approvals(&paths).header_value(), "off");
        assert!(!outbox_killed(&paths));
        assert_eq!(
            free_mode_beside(Path::new("/x/config.json")),
            Path::new("/x/free-mode")
        );
    }

    /// `spec/vectors/ledger-shared-tier.json`: `applyTierFromResponse` (here `tier_signal` + `apply_tier`,
    /// what every Rust caller does with a response) on a marker present or absent, then
    /// `lanBlockedByFreeMode`, and `isNotProResponse(status, body)`.
    #[test]
    fn ledger_shared_tier_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-shared-tier.json") {
            let name = str_at(&r, "/name");
            let dir = TestDir::new("ledger-tier");
            let paths = StatePaths::at(dir.path());
            if r["input"]["markerBefore"].as_bool().unwrap() {
                std::fs::write(paths.free_mode(), "1795960992221").unwrap();
            }
            let status = u16::try_from(r["input"]["status"].as_u64().unwrap()).unwrap();
            let body = str_at(&r, "/input/body");
            apply_tier(
                &paths,
                tier_signal(status, || Some(body.to_owned())),
                UnixMillis(1_795_960_992_221),
            );
            let got = serde_json::json!({
                "markerAfter": lan_blocked_by_free_mode(&paths),
                "notPro": is_not_pro_response(status, body),
            });
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    /// HK-87: the LAN gate blocks on ANY marker (fresh, expired, malformed) and on a stat error other
    /// than ENOENT; only a missing marker re-opens it (shared.test.ts › any marker blocks LAN…).
    #[test]
    fn lan_gate_blocks_on_any_marker_and_non_enoent_stat_error() {
        let dir = TestDir::new("tier-lan");
        let paths = StatePaths::at(dir.path());
        let now = UnixMillis(10_000_000);
        assert!(
            !lan_blocked_by_free_mode(&paths),
            "never told free: LAN open"
        );
        mark_free_mode(&paths, now);
        assert!(is_free_mode(&paths, now));
        assert!(lan_blocked_by_free_mode(&paths), "fresh marker blocks");
        mark_free_mode(
            &paths,
            UnixMillis(now.0 - i64::from(FREE_MODE_TTL_MS) - 60_000),
        );
        assert!(!is_free_mode(&paths, now), "events fail open");
        assert!(
            lan_blocked_by_free_mode(&paths),
            "expired marker still blocks"
        );
        std::fs::write(paths.free_mode(), "garbage").unwrap();
        assert!(!is_free_mode(&paths, now));
        assert!(lan_blocked_by_free_mode(&paths), "malformed marker blocks");
        clear_free_mode(&paths);
        assert!(!lan_blocked_by_free_mode(&paths), "cleared marker re-opens");

        // A state root that is a FILE: stat of `<file>/free-mode` fails with ENOTDIR, not ENOENT. Windows
        // reports PATH_NOT_FOUND there, which is "not found" (and the state-folder guard refuses a file root
        // before any entry gets here, on every platform).
        #[cfg(unix)]
        {
            let file_root = dir.path().join("not-a-dir");
            std::fs::write(&file_root, "x").unwrap();
            let broken = StatePaths::at(&file_root);
            assert_ne!(
                std::fs::metadata(broken.free_mode()).unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
            assert!(
                lan_blocked_by_free_mode(&broken),
                "a stat error other than ENOENT blocks"
            );
        }
    }
}
