//! The explicit test switches of plan 6.3, read once from the environment (mirrors `test-seams.ts`).
//!
//! Each one does nothing when its variable is unset or empty; no real install sets any of them. They
//! replace TypeScript's argv sniffing for test mode (deliberate difference D3): a switch is named,
//! documented and cannot fire by accident. Scaling seams only ever SHORTEN waits; request timeouts and
//! age gates are never scaled. The `NOMO_TEST_*` ones work in a developer's build only: production reads
//! them through `paths::process_env`, which hides them from a release (NOM-388).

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
    /// The command socket (NOM-294).
    CmdSocket,
    /// The usage collector (NOM-307).
    Usage,
    /// Nomo Desktop's menu bar icon (NOM-337): off, the companion only keeps the helper running.
    Icon,
}

impl Service {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "lan" => Service::Lan,
            "bridge" => Service::Bridge,
            "activity" => Service::Activity,
            "presence" => Service::Presence,
            "cmdsocket" => Service::CmdSocket,
            "usage" => Service::Usage,
            "icon" => Service::Icon,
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
    /// `NOMO_TEST_PROC_TAG`: the suite's stand-in processes carry `<tag> ` in front of their command line;
    /// a single process's command line loses that tag, and whole-table scans see only tagged processes.
    pub proc_tag: Option<String>,
    /// `NOMO_TEST_HOSTNAME`: the hostname for the machine-name fallback.
    pub hostname: Option<String>,
    /// `NOMO_TEST_PLATFORM`: the platform terminal focus believes it runs on (`platform()`): only
    /// `darwin` focuses anything, so `linux` makes "Open on Mac" unsupported on a Mac (BS-AD-24).
    pub test_platform: Option<String>,
    /// `NOMO_TEST_WRITE_GATE`: a hook about to write its outbox frame creates this file and waits while it
    /// exists (at most 10 s).
    pub write_gate: Option<std::path::PathBuf>,
    /// `NOMO_TEST_HOLD_GATE`: an approval hold about to POST its first card creates this file and waits
    /// while it exists (at most 10 s), so a case can land a signal between stdin and the card.
    pub hold_gate: Option<std::path::PathBuf>,
    /// `NOMO_TEST_COURIER_GATES=<dir>`: the courier pauses at two points while a file names them, so a case
    /// can force an interleaving: `<dir>/plan` at a scan before it plans (Rust: a doorbell scan, before its
    /// listing), `<dir>/lock` before a session-lock attempt, `<dir>/sweep` in the helper loop right before
    /// the sweep. While paused it writes `<dir>/<point>.waiting`, removed once the step has run (at most 10 s
    /// per pause).
    pub courier_gates: Option<std::path::PathBuf>,
    /// `NOMO_TEST_LAN_GATES=<dir>`: the LAN frame store's pass pauses after listing `sessions/` while
    /// `<dir>/pass` exists, writing `<dir>/pass.waiting` while paused (at most 10 s), so a case can hold a
    /// pass in flight across a re-pair.
    pub lan_gates: Option<std::path::PathBuf>,
    /// `NOMO_TEST_LAN_ANY_EXE=1`: a Windows helper opens its LAN socket from any path, not only as the
    /// installed engine (`lan::listener`), since the suite's helpers run from the checkout.
    pub lan_any_exe: bool,
    /// `NOMO_TEST_ACTIVITY_GATES=<dir>`: an activity cycle pauses at its start, on its blocking thread, while
    /// `<dir>/cycle` exists, writing `<dir>/cycle.waiting` while paused (at most 10 s), so a case can hold a
    /// cycle in flight across a stop (NOM-261).
    pub activity_gates: Option<std::path::PathBuf>,
    /// `NOMO_TEST_UID`: the uid the state folder's owner checks compare against ([`Self::state_uid`]).
    pub test_uid: Option<u32>,
    /// `NOMO_SKIP_WATCHDOG=1`: a hook never spawns the helper (existing seam).
    pub skip_helper: bool,
    /// `NOMO_OUTBOX`: `0` turns the outbox off, `force` treats the helper as confirmed (existing seam).
    pub outbox_mode: OutboxMode,
    /// `NOMO_NOTIFY_DEFER_MS`: the Codex notify backstop's deferral (default 3000; existing seam).
    pub notify_defer_ms: f64,
    /// `NOMO_TEST_RESOLVE_GRACE_MS`: how long a hook leaves its resolve frame to a live courier after a
    /// terminal answer (default and floor 300 ms, at most 5 s), so a slow CI runner cannot lose the race the
    /// suite measures (BS-WDB-427/428). Not a user setting.
    pub resolve_claim_grace: std::time::Duration,
    /// `NOMO_TEST_WATCHDOG_CHECK_LOG`: the OpenCode bridge appends `check` to this file for every FULL
    /// helper check it pays for (BS-AG-323, -368).
    pub watchdog_check_log: Option<std::path::PathBuf>,
}

/// The `NOMO_OUTBOX` switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxMode {
    /// Unset or any other value: the normal route rules.
    Normal,
    /// `0`: every frame is uploaded directly.
    Off,
    /// `force`: a frame may be queued without a confirmed helper.
    Force,
}

impl Seams {
    /// The uid the state folder must belong to: the whole-folder guard (plan D93, `cli::run`) and the
    /// outbox's own check compare against it. `NOMO_TEST_UID` stands for a folder another user owns (no
    /// test can `chown` without root); otherwise this process's real uid (`process.getuid()`).
    #[cfg(unix)]
    pub fn state_uid(&self) -> u32 {
        self.test_uid
            .unwrap_or_else(|| rustix::process::getuid().as_raw())
    }

    /// [`Seams::state_uid`] on Windows, which has no uid: `NOMO_TEST_UID` or 0, never compared. Privacy there is
    /// the Windows rule in base/fsx.rs (inside the profile, no reparse point on the way), not an owner check.
    #[cfg(windows)]
    pub fn state_uid(&self) -> u32 {
        self.test_uid.unwrap_or(0)
    }

    pub const DEFAULT_POLL_MS: f64 = 5000.0;
    pub const DEFAULT_IDLE_GRACE_MS: f64 = 1_800_000.0;
    pub const DEFAULT_HOLD_POLL_MS: f64 = 3000.0;
    pub const DEFAULT_CODEX_REQUIREMENTS: &'static str = "/etc/codex/requirements.toml";
    pub const DEFAULT_NOTIFY_DEFER_MS: f64 = 3000.0;
    pub const DEFAULT_RESOLVE_GRACE_MS: f64 = 300.0;
    pub const MAX_RESOLVE_GRACE_MS: f64 = 5000.0;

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
            proc_tag: trimmed(env, "NOMO_TEST_PROC_TAG"),
            hostname: trimmed(env, "NOMO_TEST_HOSTNAME"),
            test_platform: trimmed(env, "NOMO_TEST_PLATFORM"),
            write_gate: env("NOMO_TEST_WRITE_GATE")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from),
            hold_gate: env("NOMO_TEST_HOLD_GATE")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from),
            courier_gates: env("NOMO_TEST_COURIER_GATES")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from),
            lan_gates: env("NOMO_TEST_LAN_GATES")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from),
            lan_any_exe: env("NOMO_TEST_LAN_ANY_EXE").as_deref() == Some("1"),
            activity_gates: env("NOMO_TEST_ACTIVITY_GATES")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from),
            test_uid: trimmed(env, "NOMO_TEST_UID")
                .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|v| v.parse().ok()),
            skip_helper: env("NOMO_SKIP_WATCHDOG").as_deref() == Some("1"),
            outbox_mode: match env("NOMO_OUTBOX").as_deref() {
                Some("0") => OutboxMode::Off,
                Some("force") => OutboxMode::Force,
                _ => OutboxMode::Normal,
            },
            notify_defer_ms: notify_defer_ms(env),
            resolve_claim_grace: std::time::Duration::from_secs_f64(
                env_ms(
                    env,
                    "NOMO_TEST_RESOLVE_GRACE_MS",
                    Self::DEFAULT_RESOLVE_GRACE_MS,
                )
                .clamp(Self::DEFAULT_RESOLVE_GRACE_MS, Self::MAX_RESOLVE_GRACE_MS)
                    / 1000.0,
            ),
            watchdog_check_log: env("NOMO_TEST_WATCHDOG_CHECK_LOG")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from),
        }
    }
}

/// A variable trimmed (JS `trim`), `None` when unset or blank.
fn trimmed(env: &impl EnvLookup, name: &str) -> Option<String> {
    env(name)
        .map(|v| js_trim(&v).to_owned())
        .filter(|v| !v.is_empty())
}

/// `NOMO_NOTIFY_DEFER_MS` as `Number(env)`: any finite non-negative number, else the default. Unlike
/// [`env_ms`], an empty value is `Number("") = 0`, a valid zero (`codex-notify.ts` `notifyDeferMs`).
fn notify_defer_ms(env: &impl EnvLookup) -> f64 {
    match env("NOMO_NOTIFY_DEFER_MS") {
        Some(raw) => {
            let n = js_to_number(&raw);
            if n.is_finite() && n >= 0.0 {
                n
            } else {
                Seams::DEFAULT_NOTIFY_DEFER_MS
            }
        }
        None => Seams::DEFAULT_NOTIFY_DEFER_MS,
    }
}

/// `lowerOnlyMs`: a millisecond seam that can only LOWER a production budget (`min(envMs, fallback)`):
/// `NOMO_APPROVE_HOLD_DEADLINE_MS`, `NOMO_APPROVE_ENTRY_CAP_MS` for the Devin/Antigravity approval holds.
pub fn lower_only_ms(env: &impl EnvLookup, name: &str, fallback: f64) -> f64 {
    env_ms(env, name, fallback).min(fallback)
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
        assert_eq!(
            (s.proc_tag, s.hostname, s.write_gate, s.test_uid),
            (None, None, None, None)
        );
        assert!(!s.skip_helper);
        assert_eq!(s.outbox_mode, OutboxMode::Normal);
        assert_eq!(s.notify_defer_ms, 3000.0);
        assert_eq!(s.resolve_claim_grace, std::time::Duration::from_millis(300));
    }

    /// The resolve grace only ever lengthens, and never past 5 s.
    #[test]
    fn the_resolve_grace_is_bounded() {
        let grace = |v: &str| seams(&[("NOMO_TEST_RESOLVE_GRACE_MS", v)]).resolve_claim_grace;
        assert_eq!(grace("2000"), std::time::Duration::from_millis(2000));
        assert_eq!(grace("5"), std::time::Duration::from_millis(300));
        assert_eq!(grace("60000"), std::time::Duration::from_secs(5));
    }

    #[test]
    fn hook_seams() {
        let s = seams(&[
            ("NOMO_TEST_PROC_TAG", " spec-1 "),
            ("NOMO_TEST_HOSTNAME", ""),
            ("NOMO_TEST_UID", "501"),
            ("NOMO_SKIP_WATCHDOG", "1"),
            ("NOMO_OUTBOX", "force"),
            ("NOMO_NOTIFY_DEFER_MS", ""),
        ]);
        assert_eq!(s.proc_tag.as_deref(), Some("spec-1"));
        assert_eq!(s.hostname, None);
        assert_eq!(s.test_uid, Some(501));
        assert!(s.skip_helper);
        assert_eq!(s.outbox_mode, OutboxMode::Force);
        assert_eq!(s.notify_defer_ms, 0.0, "Number(\"\") is 0");
        assert_eq!(seams(&[("NOMO_TEST_UID", "-1")]).test_uid, None);
        assert!(!seams(&[("NOMO_SKIP_WATCHDOG", "true")]).skip_helper);
        assert_eq!(seams(&[("NOMO_OUTBOX", "0")]).outbox_mode, OutboxMode::Off);
        assert_eq!(
            seams(&[("NOMO_NOTIFY_DEFER_MS", "-5")]).notify_defer_ms,
            3000.0
        );
        assert_eq!(
            seams(&[("NOMO_NOTIFY_DEFER_MS", "250")]).notify_defer_ms,
            250.0
        );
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
