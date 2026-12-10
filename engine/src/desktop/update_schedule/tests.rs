//! The schedule against a stand-in clock and check: when it checks, how it backs off, that it never sleeps past
//! the cap, and what keeps it from checking at all.

use std::collections::VecDeque;

use super::*;
use crate::base::fsx::testdir::TestDir;
use crate::desktop::update_manifest;

/// A clock that moves only when the schedule sleeps, dice that always land on `frac` of the spread, and a
/// check that answers from a script. The companion "ends" (sleep says stop) once `stop_after` checks ran, or
/// after far more sleeps than any test needs (a loop that never sleeps toward its check fails that way).
struct Fake {
    now: SystemTime,
    frac: f64,
    results: VecDeque<bool>,
    stop_after: usize,
    sleeps: Vec<Duration>,
    checks: Vec<SystemTime>,
}

impl Fake {
    fn new(frac: f64, results: &[bool], stop_after: usize) -> Self {
        Fake {
            now: SystemTime::UNIX_EPOCH + h(500_000),
            frac,
            results: results.iter().copied().collect(),
            stop_after,
            sleeps: Vec::new(),
            checks: Vec::new(),
        }
    }

    /// The time between one check and the next.
    fn gaps(&self) -> Vec<Duration> {
        self.checks
            .windows(2)
            .map(|w| w[1].duration_since(w[0]).unwrap())
            .collect()
    }
}

impl Host for Fake {
    fn now(&self) -> SystemTime {
        self.now
    }

    fn sleep(&mut self, d: Duration) -> bool {
        self.sleeps.push(d);
        if self.checks.len() >= self.stop_after || self.sleeps.len() > 10_000 {
            return true;
        }
        self.now += d;
        false
    }

    fn jitter(&mut self, spread: Duration) -> Duration {
        spread.mul_f64(self.frac)
    }

    fn check(&mut self) -> bool {
        self.checks.push(self.now);
        self.results.pop_front().unwrap_or(true)
    }
}

fn state(tag: &str) -> (TestDir, StatePaths) {
    let dir = TestDir::new(tag);
    let paths = StatePaths::at(dir.path().join("state"));
    std::fs::create_dir_all(paths.sessions_dir()).unwrap();
    (dir, paths)
}

const fn h(n: u64) -> Duration {
    Duration::from_secs(n * 3600)
}

const fn m(n: u64) -> Duration {
    Duration::from_secs(n * 60)
}

#[test]
fn the_first_check_is_5_to_30_minutes_after_the_start() {
    let t0 = SystemTime::UNIX_EPOCH + h(500_000);
    assert_eq!(Plan::new(t0, Duration::ZERO).due(None, t0), t0 + m(5));
    let latest = FIRST_SPREAD.saturating_sub(Duration::from_secs(1));
    assert_eq!(
        Plan::new(t0, latest).due(None, t0),
        t0 + m(30) - Duration::from_secs(1)
    );
    // An old `last_ok` does not bring it forward, nor a fresh one push it back: the first check is the start's.
    assert_eq!(
        Plan::new(t0, Duration::ZERO).due(Some(t0 - h(100)), t0),
        t0 + m(5)
    );
    assert_eq!(Plan::new(t0, Duration::ZERO).due(Some(t0), t0), t0 + m(5));

    let (_dir, paths) = state("sched-first");
    let mut host = Fake::new(0.5, &[], 1);
    let t0 = host.now;
    run(&paths, &mut host);
    assert_eq!(host.checks, [t0 + m(5) + m(25) / 2]);
}

/// Then about daily, the spread rolled once per check (the cap's wakes never move it), and no sleep is longer
/// than [`MAX_SLEEP`]: 24 h 30 min is five sleeps.
#[test]
fn then_daily_with_the_spread_and_never_a_sleep_past_six_hours() {
    let (_dir, paths) = state("sched-daily");
    let mut host = Fake::new(0.25, &[], 3);
    run(&paths, &mut host);
    assert_eq!(host.gaps(), [h(24) + m(30), h(24) + m(30)]);
    assert!(
        host.sleeps.iter().all(|s| *s <= MAX_SLEEP),
        "{:?}",
        host.sleeps
    );
    assert!(host.sleeps.contains(&MAX_SLEEP), "{:?}", host.sleeps);
}

#[test]
fn failures_back_off_1_2_4_8_16_then_24_hours() {
    assert_eq!(
        (0..=7).map(back_off).collect::<Vec<_>>(),
        [Duration::ZERO, h(1), h(2), h(4), h(8), h(16), h(24), h(24)]
    );
    let (_dir, paths) = state("sched-backoff");
    let mut host = Fake::new(
        0.0,
        &[false, false, false, false, false, false, false, true],
        10,
    );
    run(&paths, &mut host);
    // Seven failures, then a success: daily again (no spread, `frac` is 0).
    assert_eq!(
        &host.gaps()[..8],
        [h(1), h(2), h(4), h(8), h(16), h(24), h(24), h(24)]
    );
}

/// `last_ok` is the file's (a check by hand moves the next daily one, and ends a back-off), never earlier than
/// our own check, and one in the future (a clock set back) counts as now.
#[test]
fn the_daily_check_follows_the_last_check_that_ended_well() {
    let t = SystemTime::UNIX_EPOCH + h(500_000);
    let j = m(7);
    let mut plan = Plan::new(t, Duration::ZERO);
    plan.checked(t, true, j);
    assert_eq!(plan.due(None, t), t + h(24) + j, "our own check");
    assert_eq!(plan.due(Some(t - h(3)), t), t + h(24) + j, "an older file");
    assert_eq!(
        plan.due(Some(t + h(3)), t + h(4)),
        t + h(27) + j,
        "a check by hand"
    );
    assert_eq!(
        plan.due(Some(t + h(900)), t + h(1)),
        t + h(25) + j,
        "a future one"
    );
    assert_eq!(
        plan.due(None, t - h(900)),
        t - h(900) + h(24) + j,
        "a clock set back"
    );

    plan.checked(t, false, j);
    plan.checked(t, false, j);
    assert_eq!(plan.due(Some(t - h(1)), t), t + h(2), "backing off");
    assert_eq!(
        plan.due(None, t - h(900)),
        t - h(900) + h(2),
        "backing off, a clock set back"
    );
    assert_eq!(
        plan.due(Some(t + m(30)), t + m(40)),
        t + m(30) + h(24) + j,
        "a check by hand ended well"
    );
}

#[test]
fn the_off_flag_stops_checks_until_it_is_gone() {
    let (_dir, paths) = state("sched-off");
    assert_eq!(gate(&paths, SystemTime::now()), Ok(()));
    std::fs::write(paths.no_auto_update(), b"").unwrap();
    assert_eq!(gate(&paths, SystemTime::now()), Err(Skip::Off));

    // A week with the flag: it wakes (each sleep at most MAX_SLEEP, the flag read at each) and never checks.
    let inner = Fake::new(0.0, &[], usize::MAX);
    let until = inner.now + h(24 * 7);
    let mut host = Week { inner, until };
    run(&paths, &mut host);
    assert_eq!(host.inner.checks.len(), 0);
    assert!(host.inner.sleeps.iter().all(|s| *s <= MAX_SLEEP));
    assert!(host.inner.sleeps.len() < 40, "{}", host.inner.sleeps.len());

    // Gone again: the next due time checks.
    std::fs::remove_file(paths.no_auto_update()).unwrap();
    let mut host = Fake::new(0.0, &[], 1);
    run(&paths, &mut host);
    assert_eq!(host.checks.len(), 1);
}

/// [`Fake`], ended at `until` instead of after a number of checks.
struct Week {
    inner: Fake,
    until: SystemTime,
}

impl Host for Week {
    fn now(&self) -> SystemTime {
        self.inner.now
    }
    fn sleep(&mut self, d: Duration) -> bool {
        self.inner.sleeps.push(d);
        self.inner.now += d;
        self.inner.now > self.until || self.inner.sleeps.len() > 10_000
    }
    fn jitter(&mut self, spread: Duration) -> Duration {
        self.inner.jitter(spread)
    }
    fn check(&mut self) -> bool {
        self.inner.check()
    }
}

/// A session file changed within 10 minutes, or a live hold, keeps the check off; an old file or a hold past
/// its 10 minutes does not.
#[test]
fn only_an_idle_computer_checks() {
    let (_dir, paths) = state("sched-idle");
    let sessions = paths.sessions_dir();
    assert!(sessions_idle(&sessions, SystemTime::now()), "no sessions");
    assert!(
        sessions_idle(&paths.root().join("missing"), SystemTime::now()),
        "no folder"
    );
    std::fs::write(sessions.join("s1.json"), "{}").unwrap();
    let now = SystemTime::now();
    assert_eq!(gate(&paths, now), Err(Skip::Busy));
    let later = now + QUIET + m(1);
    assert_eq!(gate(&paths, later), Ok(()));
    assert!(
        sessions_idle(&sessions, now - h(1)),
        "a file stamped in the future is not counted"
    );

    // A hold whose holder (this process) is alive and inside its 10 minutes at `later`, in a file older than
    // QUIET by then: the hold alone keeps it busy.
    let at_ms = |t: SystemTime| {
        t.duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    };
    let hold = |at: SystemTime| {
        format!(
            r#"{{"blob":"sealed","at":{},"pid":{}}}"#,
            at_ms(at),
            std::process::id()
        )
    };
    std::fs::write(sessions.join("s1.hold"), hold(later - m(1))).unwrap();
    assert_eq!(gate(&paths, later), Err(Skip::Busy));
    std::fs::write(sessions.join("s1.hold"), hold(later - m(11))).unwrap();
    assert_eq!(gate(&paths, later), Ok(()));
}

/// Busy at the due time: looked at again after QUIET, and checked once idle.
#[test]
fn a_busy_computer_is_looked_at_again_after_ten_minutes() {
    let (_dir, paths) = state("sched-busy");
    std::fs::write(paths.sessions_dir().join("s1.json"), "{}").unwrap();
    // The stand-in clock starts at the real now, so the file is 5 minutes old at the first due time.
    let mut host = Fake::new(0.0, &[], 1);
    host.now = SystemTime::now();
    let t0 = host.now;
    run(&paths, &mut host);
    assert_eq!(host.checks, [t0 + m(5) + QUIET]);
}

/// Placeholder keys (or a developer's build without its seam) give no source, and no source starts no thread,
/// so no check is ever spawned. `NOMO_DISABLE_AUTOUPDATE` starts none either.
#[test]
fn no_source_or_the_off_variable_starts_no_schedule() {
    let no_env = |_: &str| None;
    let off = |name: &str| (name == self_update::OFF_VAR).then(|| "1".to_owned());
    let zero = |name: &str| (name == self_update::OFF_VAR).then(|| "0".to_owned());
    assert!(!scheduled(&no_env, false));
    assert!(scheduled(&no_env, true));
    assert!(!scheduled(&off, true));
    assert!(scheduled(&zero, true));

    // The real decision, in this build: placeholder keys mean no source (self_update's own test), so `start`
    // returns without a thread.
    assert_eq!(
        Source::from_env(&no_env).is_some(),
        update_manifest::release_keys_configured() && !crate::hook::shim_upkeep::DEV_BUILD
    );
    let (_dir, paths) = state("sched-nokeys");
    let started = start(&paths, &paths.root().join("nomo"), &no_env);
    assert!(started.is_none() || update_manifest::release_keys_configured());
}

/// The check inherits no `NOMO_*` test seam (any case), nor the state folder (set again explicitly); the
/// developer's update seam and the rest of the environment stay.
#[test]
fn the_check_inherits_no_test_seam() {
    let names = [
        "PATH",
        "SystemRoot",
        "HTTPS_PROXY",
        "NOMO_SKIP_WATCHDOG",
        "nomo_test_now_ms",
        "NOMO_CC_DIR",
        "NOMO_DISABLE_AUTOUPDATE",
        "NOMO_UPDATE_MANIFEST_URL",
        "NOMOX",
    ];
    let removed = seam_vars(names.iter().map(OsString::from));
    assert_eq!(
        removed,
        [
            "NOMO_SKIP_WATCHDOG",
            "nomo_test_now_ms",
            "NOMO_CC_DIR",
            "NOMO_DISABLE_AUTOUPDATE"
        ]
        .map(OsString::from)
    );
}

/// The real check: the program by its full path with `update --background`, its exit code read (0 ends well),
/// the state folder handed over; a program that cannot start is a failed check with one trace line.
#[cfg(unix)]
#[test]
fn the_real_check_runs_update_background_by_full_path() {
    use std::os::unix::fs::PermissionsExt as _;
    let (dir, paths) = state("sched-real");
    let out = dir.path().join("out");
    let engine = dir.path().join("nomo");
    let script = |code: u8| {
        format!(
            "#!/bin/sh\necho \"$# $1 $2 $NOMO_CC_DIR\" > '{}'\nexit {code}\n",
            out.display()
        )
    };
    let (stop, stopped) = mpsc::channel::<()>();
    let mut host = Real {
        engine: engine.clone(),
        state_dir: Some(paths.root().to_owned()),
        trace: TraceFile::new(paths.session_trace()),
        stopped,
    };
    for (code, ok) in [(0, true), (3, false)] {
        std::fs::write(&engine, script(code)).unwrap();
        std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(host.check(), ok, "exit {code}");
        assert_eq!(
            std::fs::read_to_string(&out).unwrap().trim(),
            format!("2 update --background {}", paths.root().display())
        );
    }
    std::fs::remove_file(&engine).unwrap();
    assert!(!host.check());
    let trace = std::fs::read_to_string(paths.session_trace()).unwrap();
    assert!(
        trace.contains(r#""event":"update-schedule","result":"spawn-failed""#),
        "{trace}"
    );
    // The companion ending (the sender dropped) ends a sleep at once; a sleep with no end runs out.
    assert!(!host.sleep(Duration::from_millis(1)));
    drop(stop);
    assert!(host.sleep(DAILY));
}
