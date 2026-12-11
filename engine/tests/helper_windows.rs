//! The helper on Windows, end to end (NOM-328): the built `nomo-desktop` and `nomo`, in a throwaway profile
//! and state folder, against a closed relay port. What `tests/companion.rs` proves on Unix with signals, here
//! with what Windows has: a hard stop (`taskkill /F`) and the `watchdog.stop` request.
//!
//! The Run key itself is tested in `src/bin/nomo-desktop/run_key.rs` (under a test key of its own); these
//! companions run outside the install folder, so they never touch it.

#![cfg(windows)]

use std::fs::TryLockError;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nomo::base::config::{PairingId, PcSecret, completed_config_json};
use nomo::base::paths::StatePaths;
use nomo::base::procs::{self, Pid};
use nomo::crypto::SymmetricKey;
use nomo::helper::ownership::{
    STOP_GRACE, StopRequest, instance_lock_path, open_lock_file, read_pidfile, stop_request_path,
};
mod support;

/// The bound for anything that should happen "soon" (a spawn, an exit, a restart after the 1 s pause).
const SOON: Duration = Duration::from_secs(15);
/// A stop that was ASKED for ends well inside the grace after which it would have been forced.
const ASKED: Duration = Duration::from_secs(4);

struct Rig {
    paths: StatePaths,
    children: Vec<Child>,
    sandbox: support::Sandbox,
}

impl Rig {
    /// `None` in a release-kind build, so these tests pass there without running: the fast seams work in a
    /// developer's build only (NOM-389). CI runs them as `NOMO_DEV_BUILD=1 cargo test --test helper_windows`.
    #[expect(
        clippy::print_stderr,
        reason = "a skipped test says so: libtest has no skip, and a silent pass would read as a run"
    )]
    fn new(tag: &str) -> Option<Self> {
        if !nomo::hook::shim_upkeep::DEV_BUILD {
            eprintln!("skipped: release-kind build; run with NOMO_DEV_BUILD=1");
            return None;
        }
        let sandbox = support::Sandbox::new(&format!("helper-win-{tag}"));
        Some(Rig {
            paths: StatePaths::at(sandbox.cc().to_path_buf()),
            children: Vec::new(),
            sandbox,
        })
    }

    fn pair(&self) {
        let text = completed_config_json(
            "http://127.0.0.1:9",
            &PairingId::parse("0123456789abcdef0123456789abcdef").unwrap(),
            &PcSecret::new("secret"),
            &SymmetricKey::from_slice(&[7; 32]).unwrap(),
            None,
        )
        .unwrap();
        let tmp = self.paths.root().join("config.json.tmp");
        std::fs::write(&tmp, text.as_bytes()).unwrap();
        std::fs::rename(&tmp, self.paths.config()).unwrap();
    }

    /// Silent, no services. `poll_ms` is the helper's cycle: a long one keeps a helper in its pause, so only a
    /// stop request (not its next cycle's checks) can end it quickly.
    fn command(mut cmd: Command, poll_ms: u64) -> Command {
        cmd.env("NOMO_POLL_MS", poll_ms.to_string())
            .env(
                "NOMO_NO_SERVICES",
                "lan,bridge,activity,presence,cmdsocket,usage,icon",
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    fn start_companion(&mut self) -> usize {
        let child = Rig::command(self.sandbox.nomo_desktop(), 100)
            .spawn()
            .unwrap();
        self.children.push(child);
        self.children.len() - 1
    }

    fn start_helper(&mut self, poll_ms: u64) -> usize {
        let child = Rig::command(self.sandbox.nomo(), poll_ms)
            .arg("cc-watchdog")
            .spawn()
            .unwrap();
        self.children.push(child);
        self.children.len() - 1
    }

    fn exited(&mut self, child: usize) -> bool {
        self.children[child].try_wait().unwrap().is_some()
    }

    /// The pid of the live helper holding its lock, if one does.
    fn helper(&self) -> Option<u32> {
        let pidfile = self.paths.watchdog_pid();
        let lock = open_lock_file(&instance_lock_path(&pidfile), false).ok()?;
        if !matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock)) {
            return None;
        }
        read_pidfile(&pidfile).map(|p| p.pid.0)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(pid) = self.helper() {
            procs::terminate(Pid(pid));
        }
    }
}

fn eventually(within: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + within;
    while Instant::now() < until {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    cond()
}

/// A helper holds none of its starter's handles. Windows hands a child EVERY inheritable handle of its parent,
/// and the pipes a caller reads our output through (node, Claude Code's hook runner, `$o = npx nomo-ai`) are
/// inheritable inside our process: a long-lived child that kept them would keep the caller's read open after
/// we exit, and the caller would hang. Here: Nomo Desktop with piped output starts a helper, then ends; the
/// reader must see end-of-output at once while the helper runs on.
#[test]
fn a_started_helper_keeps_none_of_its_starters_pipes() {
    use std::io::Read as _;
    let Some(rig) = Rig::new("pipes") else {
        return;
    };
    rig.pair();
    let mut companion = Rig::command(rig.sandbox.nomo_desktop(), 100)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(
        eventually(SOON, || rig.helper().is_some()),
        "no helper started"
    );
    let helper = rig.helper().unwrap();
    let (mut out, mut err) = (
        companion.stdout.take().unwrap(),
        companion.stderr.take().unwrap(),
    );
    companion.kill().unwrap();
    companion.wait().unwrap();
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut sink = Vec::new();
        let _ = out.read_to_end(&mut sink);
        let _ = err.read_to_end(&mut sink);
        let _ = done.send(());
    });
    assert!(
        ended.recv_timeout(Duration::from_secs(5)).is_ok(),
        "the helper kept its starter's pipe open: a caller reading our output would hang"
    );
    assert!(procs::alive(Pid(helper)), "the helper did not run on");
}

/// Paired: Nomo Desktop starts a helper (no console: `CREATE_NO_WINDOW`), starts a new one when it is stopped
/// hard, and once unpaired the helper leaves and nothing starts another.
#[test]
fn the_companion_keeps_the_helper_running_while_paired() {
    let Some(mut rig) = Rig::new("keep") else {
        return;
    };
    rig.pair();
    rig.start_companion();
    assert!(
        eventually(SOON, || rig.helper().is_some()),
        "no helper started"
    );
    let first = rig.helper().unwrap();
    assert!(procs::terminate(Pid(first)));
    assert!(
        eventually(SOON, || rig.helper().is_some_and(|p| p != first)),
        "a helper stopped hard was not started again"
    );
    let second = rig.helper().unwrap();

    std::fs::remove_file(rig.paths.config()).unwrap();
    assert!(
        eventually(SOON, || !procs::alive(Pid(second))),
        "an unpaired helper kept running"
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(rig.helper(), None, "a helper started while unpaired");
}

/// Two helpers started at the same moment: one runs, the other leaves.
#[test]
fn two_helpers_started_at_once_leave_one() {
    let Some(mut rig) = Rig::new("twins") else {
        return;
    };
    rig.pair();
    let started = Instant::now();
    let (a, b) = (rig.start_helper(100), rig.start_helper(100));
    // The loser leaves at once (it sees the slot is kept), never only after a takeover wait.
    assert!(
        eventually(STOP_GRACE, || rig.exited(a) || rig.exited(b)),
        "both kept running ({:?})",
        started.elapsed()
    );
    let survivor = if rig.exited(a) { b } else { a };
    let pid = rig.children[survivor].id();
    assert!(
        eventually(SOON, || rig.helper() == Some(pid)),
        "the one left does not hold the slot"
    );
    assert!(!rig.exited(survivor));
}

/// `watchdog.stop` naming the helper ends it through its own teardown, within moments; one naming any other
/// process, or the helper's pid with another start time (a request left for an earlier process that had the
/// same pid), is ignored. The request goes with the helper.
#[test]
fn a_stop_request_stops_the_helper_it_names() {
    let Some(mut rig) = Rig::new("stop") else {
        return;
    };
    rig.pair();
    let child = rig.start_helper(60_000);
    let pid = rig.children[child].id();
    assert!(eventually(SOON, || rig.helper() == Some(pid)));
    let pidfile = rig.paths.watchdog_pid();

    let stop_file = stop_request_path(&pidfile);
    StopRequest::send(stop_file.clone(), Pid(std::process::id()));
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        !rig.exited(child),
        "stopped by a request for another process"
    );
    std::fs::write(&stop_file, format!("{pid} 1")).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(!rig.exited(child), "stopped by a stale request for its pid");

    let asked = Instant::now();
    StopRequest::send(stop_file, Pid(pid));
    assert!(
        eventually(ASKED, || rig.exited(child)),
        "the helper did not stop when asked"
    );
    assert!(asked.elapsed() < STOP_GRACE);
    assert!(rig.children[child].wait().unwrap().success());
    assert!(!pidfile.exists(), "the pidfile was not released");
    assert!(
        !stop_request_path(&pidfile).exists(),
        "the request outlived the helper"
    );
}

/// A newer helper asks the outranked one to stop as it takes over: the old one leaves within moments, long
/// before the grace after which it would be stopped hard.
#[test]
fn a_newer_helper_asks_the_outranked_one_to_stop() {
    let Some(mut rig) = Rig::new("outranked") else {
        return;
    };
    rig.pair();
    let old = rig.start_helper(60_000);
    let old_pid = rig.children[old].id();
    assert!(eventually(SOON, || rig.helper() == Some(old_pid)));
    // A bare pid reads as older than any version: the running helper is now outranked.
    std::fs::write(rig.paths.watchdog_pid(), old_pid.to_string()).unwrap();

    let started = Instant::now();
    let new = rig.start_helper(60_000);
    let new_pid = rig.children[new].id();
    assert!(
        eventually(ASKED, || rig.helper() == Some(new_pid)),
        "the newer helper did not take over in time"
    );
    assert!(started.elapsed() < STOP_GRACE, "{:?}", started.elapsed());
    // The OS lets go of a lock while its process is still exiting: the old one is gone a moment later.
    assert!(
        eventually(SOON, || rig.exited(old)),
        "the old one kept running"
    );
    assert!(
        rig.children[old].wait().unwrap().success(),
        "the old one was stopped hard, not asked"
    );
}

/// A newer Nomo Desktop asks the outranked one to quit with `companion.stop` (an update): it quits on its own
/// (exit 0; `taskkill /F` exits 1) well inside the grace, and the request goes with it.
#[test]
fn a_newer_companion_asks_the_outranked_one_to_quit() {
    let Some(mut rig) = Rig::new("companion-update") else {
        return;
    };
    let old = rig.start_companion();
    let old_pid = rig.children[old].id();
    let pidfile = rig.paths.companion_pid();
    assert!(eventually(SOON, || {
        read_pidfile(&pidfile).is_some_and(|p| p.pid.0 == old_pid)
    }));
    // A bare pid reads as older than any version: the running companion is now outranked.
    std::fs::write(&pidfile, old_pid.to_string()).unwrap();

    let started = Instant::now();
    let new = rig.start_companion();
    let new_pid = rig.children[new].id();
    assert!(
        eventually(ASKED, || rig.exited(old)),
        "the old companion did not quit when asked"
    );
    assert!(started.elapsed() < STOP_GRACE, "{:?}", started.elapsed());
    assert!(
        rig.children[old].wait().unwrap().success(),
        "the old companion was stopped hard, not asked"
    );
    assert!(
        eventually(SOON, || {
            read_pidfile(&pidfile).is_some_and(|p| p.pid.0 == new_pid)
        }),
        "the newer companion did not take over"
    );
    assert!(!rig.exited(new));
    assert!(
        !rig.paths.companion_stop().exists(),
        "the request outlived the old companion"
    );
}

/// `reset` on Windows asks the helper to stop and it does, through its own teardown (exit 0; a hard stop
/// exits 1).
#[test]
fn reset_asks_the_helper_to_stop() {
    let Some(mut rig) = Rig::new("reset") else {
        return;
    };
    rig.pair();
    let child = rig.start_helper(60_000);
    let pid = rig.children[child].id();
    assert!(eventually(SOON, || rig.helper() == Some(pid)));
    let out = Rig::command(rig.sandbox.nomo(), 100)
        .arg("reset")
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    assert!(out.starts_with("Stopped the watchdog"), "{out}");
    assert!(
        rig.children[child].wait().unwrap().success(),
        "stopped hard, not asked"
    );
    assert!(
        !stop_request_path(&rig.paths.watchdog_pid()).exists(),
        "the request outlived the helper"
    );
}
