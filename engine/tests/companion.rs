//! Nomo Desktop and the real helper, end to end (NOM-338): the built `nomo-desktop` starts the built `nomo`
//! beside it, in a throwaway HOME and state folder, against a closed relay port. Fast seams (100 ms cycles,
//! a 600 ms idle grace) stand in for the 5 s / 30 min defaults; the rules under test do not depend on them.
//!
//! Unix only: the helper's Windows start (no console window, the Run key) is NOM-328, and these drive it with
//! SIGKILL/SIGTERM.

#![cfg(unix)]

use std::fs::TryLockError;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nomo::base::config::{PairingId, PcSecret, completed_config_json};
use nomo::base::paths::StatePaths;
use nomo::crypto::SymmetricKey;
mod support;

use nomo::helper::ownership::{
    ensure_helper_with, instance_lock_path, open_lock_file, read_pidfile,
};

const IDLE_GRACE_MS: u64 = 600;
/// Comfortably past the grace plus a few cycles: an idle helper with no companion is gone well before.
const PAST_GRACE: Duration = Duration::from_millis(2_500);
/// Past the companion's restart of a helper that stopped young: its 2 s handover grace plus the first 1 s
/// pause, with room.
const PAST_RESTART: Duration = Duration::from_secs(5);
/// The bound for anything that should happen "soon" (a spawn, an exit, a restart after the 1 s pause).
const SOON: Duration = Duration::from_secs(15);

struct Rig {
    paths: StatePaths,
    children: Vec<Child>,
    /// Last, so its folder is removed after `Drop` has stopped everything that ran in it.
    sandbox: support::Sandbox,
}

impl Rig {
    /// `None` in a release-kind build, so these tests pass there without running: the fast seams work in a
    /// developer's build only (NOM-389). CI runs them as `NOMO_DEV_BUILD=1 cargo test --test companion`.
    #[expect(
        clippy::print_stderr,
        reason = "a skipped test says so: libtest has no skip, and a silent pass would read as a run"
    )]
    fn new(tag: &str) -> Option<Self> {
        if !nomo::hook::shim_upkeep::DEV_BUILD {
            eprintln!("skipped: release-kind build; run with NOMO_DEV_BUILD=1");
            return None;
        }
        let sandbox = support::Sandbox::new(&format!("companion-{tag}"));
        Some(Rig {
            paths: StatePaths::at(sandbox.cc().to_path_buf()),
            children: Vec::new(),
            sandbox,
        })
    }

    fn pair(&self) {
        self.pair_with("http://127.0.0.1:9");
    }

    fn pair_with(&self, url: &str) {
        let text = completed_config_json(
            url,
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

    fn unpair(&self) {
        std::fs::remove_file(self.paths.config()).unwrap();
    }

    /// A sandboxed program (nothing of the real user's environment) with the fast seams, silent.
    fn command(mut cmd: Command) -> Command {
        cmd.env("NOMO_POLL_MS", "100")
            .env("NOMO_IDLE_GRACE_MS", IDLE_GRACE_MS.to_string())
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
        let child = Rig::command(self.sandbox.nomo_desktop()).spawn().unwrap();
        self.children.push(child);
        self.children.len() - 1
    }

    /// `nomo <args>` run to the end; its stdout.
    fn run(&self, args: &[&str]) -> String {
        let out = Rig::command(self.sandbox.nomo())
            .args(args)
            .stdout(Stdio::piped())
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    }

    fn start_helper(&mut self) -> usize {
        let child = Rig::command(self.sandbox.nomo())
            .arg("cc-watchdog")
            .spawn()
            .unwrap();
        self.children.push(child);
        self.children.len() - 1
    }

    /// Has our own child exited? (Reaped here: an unreaped child stays a zombie that `kill(pid, 0)` still finds.)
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

    fn signal(pid: u32, signal: rustix::process::Signal) {
        let pid = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
        let _ = rustix::process::kill_process(pid, signal);
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(pid) = self.helper() {
            Rig::signal(pid, rustix::process::Signal::KILL);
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

/// A process that is not our child has exited (its parent, the companion or init, reaped it).
fn gone(pid: u32) -> bool {
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    rustix::process::test_kill_process(pid).is_err()
}

/// Paired: the companion starts a helper, keeps it past the idle grace, starts a new one when it is killed
/// hard, and quitting the companion leaves the helper running (never signalled) until it idles out.
#[test]
fn the_companion_keeps_the_helper_running_and_quitting_it_stops_nothing() {
    let Some(mut rig) = Rig::new("keep") else {
        return;
    };
    rig.pair();
    let companion = rig.start_companion();
    assert!(
        eventually(SOON, || rig.helper().is_some()),
        "no helper started"
    );
    let first = rig.helper().unwrap();

    std::thread::sleep(PAST_GRACE);
    assert_eq!(
        rig.helper(),
        Some(first),
        "the helper idled out with a companion running"
    );

    Rig::signal(first, rustix::process::Signal::KILL);
    assert!(
        eventually(SOON, || rig.helper().is_some_and(|p| p != first)),
        "a helper killed hard was not started again"
    );
    let second = rig.helper().unwrap();

    // Quit the companion (SIGTERM, as a logout or `kill` does; the tray's Quit ends the process the same way).
    let child = &mut rig.children[companion];
    Rig::signal(child.id(), rustix::process::Signal::TERM);
    child.wait().unwrap();
    assert_eq!(
        rig.helper(),
        Some(second),
        "quitting the companion touched the helper"
    );
    assert!(rig.paths.config().exists(), "and never unpaired");
    // Back to the old rule: it stops once idle.
    assert!(
        eventually(SOON, || gone(second)),
        "the helper never idled out after the companion quit"
    );
}

/// Unpaired: nothing is started until a pairing appears; an unpair (the helper exits at once) is not undone.
#[test]
fn an_unpaired_companion_starts_nothing() {
    let Some(mut rig) = Rig::new("unpaired") else {
        return;
    };
    rig.start_companion();
    std::thread::sleep(PAST_GRACE);
    assert_eq!(rig.helper(), None, "a helper was started while unpaired");
    assert!(!rig.paths.watchdog_pid().exists());

    rig.pair();
    assert!(
        eventually(SOON, || rig.helper().is_some()),
        "pairing did not start the helper"
    );
    let helper = rig.helper().unwrap();

    rig.unpair();
    assert!(
        eventually(SOON, || gone(helper)),
        "an unpaired helper kept running"
    );
    std::thread::sleep(PAST_GRACE);
    assert_eq!(
        rig.helper(),
        None,
        "the companion started a helper while unpaired"
    );
}

/// The helper's rule on its own: no idle exit while a live companion holds the lock; the idle exit again once
/// it lets go.
#[test]
fn the_helper_idles_out_only_without_a_companion() {
    let Some(mut rig) = Rig::new("rule") else {
        return;
    };
    rig.pair();
    let claim = nomo::desktop::claim_companion(&rig.paths);
    assert!(claim.is_ok());
    let child = rig.start_helper();
    assert!(eventually(SOON, || rig.helper().is_some()));
    let helper = rig.helper().unwrap();
    std::thread::sleep(PAST_GRACE);
    assert_eq!(
        rig.helper(),
        Some(helper),
        "idled out while the companion held its lock"
    );
    assert!(!rig.exited(child));
    drop(claim);
    assert!(
        eventually(SOON, || rig.exited(child)),
        "kept running with no companion"
    );
}

/// A companion killed hard (no code of its own runs) still lets go of its lock: the helper idles out and
/// nothing starts it again.
#[test]
fn a_companion_killed_hard_lets_the_helper_idle_out() {
    let Some(mut rig) = Rig::new("killed") else {
        return;
    };
    rig.pair();
    let companion = rig.start_companion();
    assert!(eventually(SOON, || rig.helper().is_some()));
    let helper = rig.helper().unwrap();
    let child = &mut rig.children[companion];
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        eventually(SOON, || gone(helper)),
        "the helper never idled out"
    );
    std::thread::sleep(PAST_GRACE);
    assert_eq!(rig.helper(), None);
}

#[test]
fn the_companion_finds_the_engine_beside_itself() {
    assert_eq!(
        nomo::desktop::engine_beside(support::nomo_desktop_file()).as_deref(),
        Some(support::nomo_file())
    );
}

/// NOM-345: a Nomo Desktop stuck while it holds `reset.lock` (this test holds it shared, as a Nomo Desktop
/// start does, beside a live companion) no longer hangs `reset`: it gives up within its wait (3 s at this time
/// scale), says Nomo Desktop is stuck, exits 1 and changes nothing, so the helper still runs. Held
/// exclusively, as a reset holds it, the blame goes to another reset.
#[test]
fn reset_gives_up_on_a_stuck_holder_of_the_reset_lock() {
    let Some(mut rig) = Rig::new("reset-stuck") else {
        return;
    };
    rig.pair();
    rig.start_companion();
    assert!(eventually(SOON, || rig.helper().is_some()));
    let helper = rig.helper().unwrap();

    let held_up_reset = || {
        let started = Instant::now();
        let out = Rig::command(rig.sandbox.nomo())
            .arg("reset")
            .env("NOMO_TIME_SCALE", "0.1")
            .stdout(Stdio::piped())
            .output()
            .unwrap();
        assert!(started.elapsed() < SOON, "{:?}", started.elapsed());
        assert_eq!(out.status.code(), Some(1));
        String::from_utf8(out.stdout).unwrap()
    };
    let held = open_lock_file(&rig.paths.reset_lock(), true).unwrap();
    held.lock_shared().unwrap();
    let out = held_up_reset();
    assert!(out.starts_with("Waiting for Nomo Desktop"), "{out}");
    assert!(
        out.contains("Nothing was reset: Nomo Desktop seems stuck"),
        "{out}"
    );
    held.unlock().unwrap();

    held.lock().unwrap();
    let out = held_up_reset();
    assert!(out.starts_with("Waiting for another reset"), "{out}");
    assert!(
        out.contains("Nothing was reset: another reset is still running"),
        "{out}"
    );
    assert_eq!(
        rig.helper(),
        Some(helper),
        "a held-up reset stopped the helper"
    );
    drop(held);
}

/// The companion waits for `reset` (bug 1 of the PR #84 review). Reset holds `reset.lock` from before it stops
/// the helper until it returns, and the companion takes that lock (shared) before it starts one, so no courier
/// replays the frames reset is clearing and no second activity scan writes beside reset's.
#[test]
fn reset_and_the_companion_take_turns() {
    let Some(mut rig) = Rig::new("reset") else {
        return;
    };
    rig.pair();
    rig.start_companion();
    assert!(eventually(SOON, || rig.helper().is_some()));
    let first = rig.helper().unwrap();

    // Reset waits for the lock: while this test holds it, a reset neither runs nor stops the helper.
    let held = open_lock_file(&rig.paths.reset_lock(), true).unwrap();
    held.lock().unwrap();
    let mut reset = Rig::command(rig.sandbox.nomo())
        .arg("reset")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(PAST_GRACE);
    assert!(
        reset.try_wait().unwrap().is_none(),
        "reset ran without the lock"
    );
    assert_eq!(rig.helper(), Some(first));

    // The companion waits for it too: a helper that stops while a reset holds the lock is not started again,
    // even past the companion's handover grace and restart pause.
    Rig::signal(first, rustix::process::Signal::TERM);
    assert!(eventually(SOON, || gone(first)));
    std::thread::sleep(PAST_RESTART);
    assert_eq!(rig.helper(), None, "a helper started during a reset");

    // Lock let go: the reset runs (nothing left to stop), then the companion starts the helper again.
    drop(held);
    let out = reset.wait_with_output().unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.starts_with("Waiting for another reset to finish"),
        "{out}"
    );
    assert!(out.contains("\nNo watchdog running.\n"), "{out}");
    assert!(
        eventually(SOON, || rig.helper().is_some()),
        "no helper after reset"
    );

    // With a helper to stop, reset says Nomo Desktop starts it again.
    let out = rig.run(&["reset"]);
    assert!(
        out.starts_with(
            "Stopped the watchdog (Nomo Desktop starts it again when this reset is done)."
        ),
        "{out}"
    );
    assert!(eventually(SOON, || rig.helper().is_some()));
}

/// A helper the companion started runs in the login session's environment (bug 2 of the review); the first
/// hook replaces it ONCE with a helper in its own, and the companion keeps that one: no fight.
#[test]
fn a_hook_replaces_a_helper_the_companion_started_once() {
    let Some(mut rig) = Rig::new("handover") else {
        return;
    };
    rig.pair();
    rig.start_companion();
    assert!(eventually(SOON, || rig.helper().is_some()));
    let first = rig.helper().unwrap();
    let pidfile = rig.paths.watchdog_pid();
    assert!(read_pidfile(&pidfile).unwrap().from_desktop);

    // The hook's own call (`ensure_helper`), here with the hook's spawn done by the rig.
    let mut spawn = false;
    let status = ensure_helper_with(&pidfile, false, false, &mut || spawn = true);
    assert!(
        !status.confirmed && spawn,
        "a hook kept the Desktop-started helper"
    );
    let hook = rig.start_helper();
    let hook_pid = rig.children[hook].id();
    assert!(
        eventually(SOON, || rig.helper() == Some(hook_pid)),
        "the hook's helper never took over"
    );
    assert!(eventually(SOON, || gone(first)));
    assert!(!read_pidfile(&pidfile).unwrap().from_desktop);

    // Past the companion's handover grace: it kept the hook's helper, and the next hook keeps it too.
    std::thread::sleep(PAST_GRACE);
    assert_eq!(
        rig.helper(),
        Some(hook_pid),
        "the companion fought the hook"
    );
    assert!(!rig.exited(hook));
    let mut spawn = false;
    let status = ensure_helper_with(&pidfile, false, false, &mut || spawn = true);
    assert!(status.confirmed && !spawn, "replaced twice: {status:?}");
}

/// A plugin update while the companion runs: a NEWER helper takes the slot and the companion leaves it alone
/// (newest wins, no fight); once it is gone, the companion starts its own build again. The newer helper is a
/// stand-in that does what one does: wait for the lock, then write its pidfile.
#[test]
fn a_newer_helper_wins_and_the_companion_does_not_fight_it() {
    let Some(mut rig) = Rig::new("update") else {
        return;
    };
    rig.pair();
    rig.start_companion();
    assert!(eventually(SOON, || rig.helper().is_some()));
    let first = rig.helper().unwrap();
    let pidfile = rig.paths.watchdog_pid();
    let lock = instance_lock_path(&pidfile);
    // The update's hook: SIGTERM to the outranked helper, a newer one started in the same breath.
    let script = r#"use Fcntl ':flock'; open(my $l, '>>', $ARGV[0]) or die; flock($l, LOCK_EX) or die;
        open(my $p, '>', "$ARGV[1].tmp") or die; print $p "$$ 9.9.9 newer"; close $p;
        rename("$ARGV[1].tmp", $ARGV[1]) or die; sleep 60;"#;
    Rig::signal(first, rustix::process::Signal::TERM);
    let mut perl = Command::new("/usr/bin/perl");
    perl.env_clear();
    let newer = Rig::command(perl)
        .args(["-e", script])
        .arg(&lock)
        .arg(&pidfile)
        .arg("cc-watchdog")
        .spawn()
        .unwrap();
    let newer_pid = newer.id();
    rig.children.push(newer);
    let newer = rig.children.len() - 1;
    assert!(
        eventually(SOON, || rig.helper() == Some(newer_pid)),
        "the newer helper never took the slot"
    );
    std::thread::sleep(PAST_GRACE);
    assert!(!rig.exited(newer), "the companion stopped the newer helper");
    assert_eq!(rig.helper(), Some(newer_pid), "the companion fought it");

    rig.children[newer].kill().unwrap();
    rig.children[newer].wait().unwrap();
    assert!(
        eventually(SOON, || rig.helper().is_some_and(|p| p != newer_pid)),
        "the companion did not start its own once the newer one was gone"
    );
}

/// Every exit lets go of `watchdog.lock` a moment before the process is gone: the OS closes a process's files
/// while it is still exiting, so for that moment its pid reads as a live helper, and nothing rings once it is
/// gone. The companion counts the lock, never that pid, as the successor. Here the newer helper's stand-in
/// lets go of its lock on SIGTERM and stays 1 s before it exits; the real window is far shorter, and CI hit it
/// under load (the companion took the dying helper for its successor and never started one).
#[test]
fn a_helper_still_exiting_after_it_let_go_of_its_lock_is_not_a_successor() {
    let Some(mut rig) = Rig::new("exiting") else {
        return;
    };
    rig.pair();
    rig.start_companion();
    assert!(eventually(SOON, || rig.helper().is_some()));
    let first = rig.helper().unwrap();
    let pidfile = rig.paths.watchdog_pid();
    let lock = instance_lock_path(&pidfile);
    let script = r#"use Fcntl ':flock'; open(my $l, '>>', $ARGV[0]) or die;
        $SIG{TERM} = sub { flock($l, LOCK_UN); select(undef, undef, undef, 1); exit 0 };
        flock($l, LOCK_EX) or die;
        open(my $p, '>', "$ARGV[1].tmp") or die; print $p "$$ 9.9.9 newer"; close $p;
        rename("$ARGV[1].tmp", $ARGV[1]) or die; sleep 60;"#;
    Rig::signal(first, rustix::process::Signal::TERM);
    let mut perl = Command::new("/usr/bin/perl");
    perl.env_clear();
    let newer = Rig::command(perl)
        .args(["-e", script])
        .arg(&lock)
        .arg(&pidfile)
        .arg("cc-watchdog")
        .spawn()
        .unwrap();
    let newer_pid = newer.id();
    rig.children.push(newer);
    assert!(
        eventually(SOON, || rig.helper() == Some(newer_pid)),
        "the newer helper never took the slot"
    );

    // Not reaped here: it exits 1 s after letting go and stays a zombie, as an unreaped helper would.
    Rig::signal(newer_pid, rustix::process::Signal::TERM);
    assert!(
        eventually(SOON, || rig.helper().is_some_and(|p| p != newer_pid)),
        "the companion took the exiting helper for its successor and started none"
    );
}

/// The same window at a start: the companion starts while the pidfile names a helper that let go of its lock
/// and is still exiting. A helper takes its lock before it writes its pidfile, so a free lock means that one is
/// gone: the companion starts its own after its short pause, instead of following the dying pid for
/// `START_WAIT` (20 s, longer than [`SOON`]) or for good. The stand-in lets go at once and exits 3 s later.
#[test]
fn a_start_takes_a_helper_that_let_go_of_its_lock_for_gone() {
    let Some(mut rig) = Rig::new("letgo") else {
        return;
    };
    rig.pair();
    let pidfile = rig.paths.watchdog_pid();
    let lock = instance_lock_path(&pidfile);
    let script = r#"use Fcntl ':flock'; open(my $l, '>>', $ARGV[0]) or die; flock($l, LOCK_EX) or die;
        open(my $p, '>', "$ARGV[1].tmp") or die; print $p "$$ 9.9.9 newer"; close $p;
        rename("$ARGV[1].tmp", $ARGV[1]) or die; flock($l, LOCK_UN); sleep 3;"#;
    let mut perl = Command::new("/usr/bin/perl");
    perl.env_clear();
    let exiting = Rig::command(perl)
        .args(["-e", script])
        .arg(&lock)
        .arg(&pidfile)
        .arg("cc-watchdog")
        .spawn()
        .unwrap();
    let exiting_pid = exiting.id();
    rig.children.push(exiting);
    // Not reaped here: once it exits it stays a zombie, as an unreaped helper would.
    assert!(eventually(SOON, || {
        read_pidfile(&pidfile).is_some_and(|p| p.pid.0 == exiting_pid) && rig.helper().is_none()
    }));
    rig.start_companion();
    assert!(
        eventually(SOON, || rig.helper().is_some_and(|p| p != exiting_pid)),
        "the companion followed a helper that had let go of its lock and started none"
    );
}

/// A newer Nomo Desktop (the app updated in place) takes over from the running older one: SIGTERM to it, then
/// the lock once it let go. The helper is left running throughout.
#[test]
fn a_newer_companion_takes_over_from_an_older_one() {
    let Some(mut rig) = Rig::new("takeover") else {
        return;
    };
    rig.pair();
    let old = rig.start_companion();
    let old_pid = rig.children[old].id();
    assert!(eventually(SOON, || rig.helper().is_some()));
    let helper = rig.helper().unwrap();
    assert_eq!(
        read_pidfile(&rig.paths.companion_pid()).map(|p| p.pid.0),
        Some(old_pid)
    );
    // The running one is now an older build (a bare pid reads as older than any version).
    std::fs::write(rig.paths.companion_pid(), old_pid.to_string()).unwrap();

    let new = rig.start_companion();
    let new_pid = rig.children[new].id();
    assert!(
        eventually(SOON, || rig.exited(old)),
        "the older companion was not asked to stop"
    );
    assert!(
        eventually(SOON, || read_pidfile(&rig.paths.companion_pid())
            .is_some_and(|p| p.pid.0 == new_pid)),
        "the newer companion did not take the slot"
    );
    assert!(nomo::desktop::companion_alive(&rig.paths));
    assert!(!rig.exited(new));
    assert_eq!(rig.helper(), Some(helper), "the helper was touched");
}
