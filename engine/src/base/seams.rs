//! The explicit test switches of plan 6.3, read once from the environment (mirrors `test-seams.ts`).
//!
//! Each one does nothing when its variable is unset or empty; no real install sets any of them. They
//! replace TypeScript's argv sniffing for test mode (deliberate difference D3): a switch is named,
//! documented and cannot fire by accident. Scaling seams only ever SHORTEN waits; request timeouts and
//! age gates are never scaled.

use std::collections::HashSet;

use super::clock::Clock;
use super::jsstr::{js_to_number, js_trim};
use super::paths::EnvLookup;

/// A helper service `NOMO_NO_SERVICES` can switch off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Service {
    Lan,
    Bridge,
    Activity,
    Presence,
}

impl Service {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "lan" => Service::Lan,
            "bridge" => Service::Bridge,
            "activity" => Service::Activity,
            "presence" => Service::Presence,
            _ => return None,
        })
    }
}

/// Every seam's value for this process.
#[derive(Debug, Clone)]
pub struct Seams {
    /// `NOMO_TEST_NOW_MS`.
    pub clock: Clock,
    /// `NOMO_POLL_MS`: the helper's sweep interval.
    pub poll_ms: f64,
    /// `NOMO_IDLE_GRACE_MS`: the helper's idle exit.
    pub idle_grace_ms: f64,
    /// `NOMO_HOLD_POLL_MS` as a factor of the 3000 ms poll (1 when unset).
    pub hold_scale: f64,
    /// `NOMO_TIME_SCALE`: a factor in (0, 1] for the helper's background intervals (1 when unset).
    pub time_scale: f64,
    /// `NOMO_NO_SERVICES`.
    pub disabled: HashSet<Service>,
    /// `NOMO_TEST_PROC_ROOT`: process-table scans see only descendants of this pid.
    pub proc_scope_root: Option<u32>,
    /// `NOMO_CODEX_REQUIREMENTS_PATH`.
    pub codex_requirements_path: String,
}

impl Seams {
    pub const DEFAULT_POLL_MS: f64 = 5000.0;
    pub const DEFAULT_IDLE_GRACE_MS: f64 = 1_800_000.0;
    pub const DEFAULT_HOLD_POLL_MS: f64 = 3000.0;
    pub const DEFAULT_CODEX_REQUIREMENTS: &'static str = "/etc/codex/requirements.toml";

    pub fn from_env(env: &impl EnvLookup) -> Self {
        let hold_ms = env_ms(env, "NOMO_HOLD_POLL_MS", Self::DEFAULT_HOLD_POLL_MS);
        Self {
            clock: Clock::starting_at(
                env("NOMO_TEST_NOW_MS")
                    .filter(|v| !js_trim(v).is_empty())
                    .map(|v| js_to_number(&v)),
            ),
            poll_ms: env_ms(env, "NOMO_POLL_MS", Self::DEFAULT_POLL_MS),
            idle_grace_ms: env_ms(env, "NOMO_IDLE_GRACE_MS", Self::DEFAULT_IDLE_GRACE_MS),
            hold_scale: if hold_ms > 0.0 {
                hold_ms / Self::DEFAULT_HOLD_POLL_MS
            } else {
                1.0
            },
            time_scale: env("NOMO_TIME_SCALE")
                .filter(|v| !js_trim(v).is_empty())
                .map(|v| js_to_number(&v))
                .filter(|n| *n > 0.0 && *n <= 1.0)
                .unwrap_or(1.0),
            disabled: env("NOMO_NO_SERVICES")
                .unwrap_or_default()
                .split(',')
                .filter_map(|s| Service::parse(&js_trim(s).to_lowercase()))
                .collect(),
            proc_scope_root: env("NOMO_TEST_PROC_ROOT").and_then(|v| proc_root(js_to_number(&v))),
            codex_requirements_path: env("NOMO_CODEX_REQUIREMENTS_PATH")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| Self::DEFAULT_CODEX_REQUIREMENTS.to_owned()),
        }
    }
}

/// A millisecond setting, or `fallback` when unset, blank, negative or not a number (`envMs`).
fn env_ms(env: &impl EnvLookup, name: &str, fallback: f64) -> f64 {
    match env(name) {
        Some(raw) if !js_trim(&raw).is_empty() => {
            let n = js_to_number(&raw);
            if n.is_finite() && n >= 0.0 {
                n
            } else {
                fallback
            }
        }
        _ => fallback,
    }
}

/// An integer pid above 1, else no scope (`procScopeRoot`).
fn proc_root(n: f64) -> Option<u32> {
    if n.fract() == 0.0 && n > 1.0 && n <= f64::from(u32::MAX) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked above: a whole number in 2..=u32::MAX"
        )]
        let pid = n as u32;
        Some(pid)
    } else {
        None
    }
}

/// `ms` times a factor, whole and at least 1 ms; exactly `ms` when the factor is 1 (`scaled`).
pub fn scaled(ms: f64, factor: f64) -> f64 {
    if (factor - 1.0).abs() < f64::EPSILON {
        ms
    } else {
        (ms * factor).round().max(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn seams(pairs: &[(&str, &str)]) -> Seams {
        let map: HashMap<&str, &str> = pairs.iter().copied().collect();
        Seams::from_env(&|k: &str| map.get(k).map(|v| (*v).to_owned()))
    }

    #[test]
    fn unset_seams_are_inert() {
        let s = seams(&[]);
        assert_eq!(
            (s.poll_ms, s.idle_grace_ms, s.hold_scale, s.time_scale),
            (5000.0, 1_800_000.0, 1.0, 1.0)
        );
        assert!(s.disabled.is_empty());
        assert_eq!(s.proc_scope_root, None);
        assert_eq!(s.codex_requirements_path, "/etc/codex/requirements.toml");
    }

    #[test]
    fn set_seams_parse_like_typescript() {
        let s = seams(&[
            ("NOMO_POLL_MS", "50"),
            ("NOMO_IDLE_GRACE_MS", "-1"),
            ("NOMO_HOLD_POLL_MS", "300"),
            ("NOMO_TIME_SCALE", "2"),
            ("NOMO_NO_SERVICES", " LAN, presence,bogus,"),
            ("NOMO_TEST_PROC_ROOT", "0x10"),
        ]);
        assert_eq!(
            (s.poll_ms, s.idle_grace_ms, s.hold_scale, s.time_scale),
            (50.0, 1_800_000.0, 0.1, 1.0)
        );
        assert_eq!(
            s.disabled,
            [Service::Lan, Service::Presence].into_iter().collect()
        );
        assert_eq!(s.proc_scope_root, Some(16));
        assert_eq!(seams(&[("NOMO_TEST_PROC_ROOT", "1")]).proc_scope_root, None);
        assert_eq!(
            seams(&[("NOMO_TEST_PROC_ROOT", "12.5")]).proc_scope_root,
            None
        );
        assert_eq!(scaled(5000.0, 1.0), 5000.0);
        assert_eq!(scaled(5000.0, 0.0001), 1.0);
        assert_eq!(scaled(5000.0, 0.5), 2500.0);
    }
}
