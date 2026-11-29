//! The pairing's tier marker, the shared gone-strike counter, the revoke teardown, and the local
//! `no-hold` / `no-outbox` switches (`shared.ts:199-302`, `:525-548`, `:2496-2554`).

use std::path::Path;

use super::clock::UnixMillis;
use super::fsx;
use super::jsstr::{js_parse_int, js_to_number};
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

/// The consecutive-gone count: missing, unparseable or ≤ 0 reads as 0, so a corrupt marker restarts the
/// count rather than ever tearing a pairing down early.
pub fn read_gone_strikes(paths: &StatePaths) -> u32 {
    fsx::read_limited(&paths.gone_strikes(), MARKER_READ_LIMIT)
        .ok()
        .and_then(|t| js_parse_int(&t))
        .filter(|n| n.is_finite() && *n > 0.0)
        .map_or(0, |n| {
            if n >= f64::from(u32::MAX) {
                u32::MAX
            } else {
                n_to_u32(n)
            }
        })
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "callers pass a finite value in 1..u32::MAX"
)]
fn n_to_u32(n: f64) -> u32 {
    n as u32
}

/// Any delivered event or non-gone status, from either poster, breaks the streak.
pub fn reset_gone_strikes(paths: &StatePaths) {
    fsx::remove_if_present(&paths.gone_strikes());
}

/// Record one 404/410 and return the new count; the caller tears down at [`GONE_STRIKE_LIMIT`].
/// Deliberately unlocked: two posters striking at once may lose an increment, which only delays a
/// teardown by one event, and one strike alone is always below the limit. Umask-default mode, as today.
pub fn record_gone_strike(paths: &StatePaths) -> u32 {
    let next = read_gone_strikes(paths).saturating_add(1);
    let _ = fsx::atomic_write(&paths.gone_strikes(), next.to_string().as_bytes(), None);
    next
}

/// The revoke teardown (`removeRevokedConfig`): config, last-send, gone-strikes and free-mode go, so
/// `status` stops reporting "paired" the moment the phone forgets this computer.
pub fn remove_revoked_config(paths: &StatePaths) {
    for path in [
        paths.config(),
        paths.last_send(),
        paths.gone_strikes(),
        paths.free_mode(),
    ] {
        fsx::remove_if_present(&path);
    }
}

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
    fn gone_strikes_and_teardown() {
        let dir = TestDir::new("strikes");
        let paths = StatePaths::at(dir.path());
        assert_eq!(read_gone_strikes(&paths), 0);
        assert_eq!(record_gone_strike(&paths), 1);
        assert_eq!(record_gone_strike(&paths), 2);
        std::fs::write(paths.gone_strikes(), "x").unwrap();
        assert_eq!(read_gone_strikes(&paths), 0);
        std::fs::write(paths.gone_strikes(), "3 junk").unwrap();
        assert_eq!(read_gone_strikes(&paths), 3);
        reset_gone_strikes(&paths);
        assert_eq!(read_gone_strikes(&paths), 0);
        for p in [
            paths.config(),
            paths.last_send(),
            paths.gone_strikes(),
            paths.free_mode(),
        ] {
            std::fs::write(p, "x").unwrap();
        }
        remove_revoked_config(&paths);
        assert!(
            !paths.config().exists()
                && !paths.free_mode().exists()
                && !paths.gone_strikes().exists()
                && !paths.last_send().exists()
        );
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
}
