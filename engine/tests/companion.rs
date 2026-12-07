//! Nomo Desktop and the real helper, end to end (NOM-338): the built `nomo-desktop` starts the built `nomo`
//! beside it, in a throwaway HOME and state folder, against a closed relay port. Fast seams (100 ms cycles,
//! a 600 ms idle grace) stand in for the 5 s / 30 min defaults; the rules under test do not depend on them.
//!
//! Unix only: the helper's Windows start (no console window, the Run key) is NOM-328, and these drive it with
//! SIGKILL/SIGTERM.

#![cfg(unix)]

use std::fs::TryLockError;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use nomo::base::config::{PairingId, PcSecret, completed_config_json};
use nomo::base::paths::StatePaths;
use nomo::crypto::SymmetricKey;
use nomo::helper::ownership::{instance_lock_path, open_lock_file, read_pidfile};

const IDLE_GRACE_MS: u64 = 600;
/// Comfortably past the grace plus a few cycles: an idle helper with no companion is gone well before.
const PAST_GRACE: Duration = Duration::from_millis(2_500);
/// The bound for anything that should happen "soon" (a spawn, an exit, a restart after the 1 s pause).
const SOON: Duration = Duration::from_secs(15);

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Rig {
    dir: PathBuf,
    home: PathBuf,
    paths: StatePaths,
    children: Vec<Child>,
}

impl Rig {
    fn new(tag: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("nomo-companion-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let root = home.join(".config").join("cc-status");
        std::fs::create_dir_all(&root).unwrap();
        for p in [&dir, &home, &root] {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        Rig {
            dir,
            home,
            paths: StatePaths::at(root),
            children: Vec::new(),
        }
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

    fn unpair(&self) {
        std::fs::remove_file(self.paths.config()).unwrap();
    }

    /// A program run with nothing of the real user's environment: this rig's HOME and state folder only.
    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .env("NOMO_CC_DIR", self.paths.root())
            .env("NOMO_POLL_MS", "100")
            .env("NOMO_IDLE_GRACE_MS", IDLE_GRACE_MS.to_string())
            .env(
                "NOMO_NO_SERVICES",
                "lan,bridge,activity,presence,cmdsocket,usage",
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    fn start_companion(&mut self) -> usize {
        let child = self
            .command(env!("CARGO_BIN_EXE_nomo-desktop"))
            .spawn()
            .unwrap();
        self.children.push(child);
        self.children.len() - 1
    }

    fn start_helper(&mut self) -> usize {
        let child = self
            .command(env!("CARGO_BIN_EXE_nomo"))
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
        let _ = std::fs::remove_dir_all(&self.dir);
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
    let mut rig = Rig::new("keep");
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
    let mut rig = Rig::new("unpaired");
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
    let mut rig = Rig::new("rule");
    rig.pair();
    let claim = nomo::desktop::claim_companion(&rig.paths);
    assert!(claim.is_some());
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
    let mut rig = Rig::new("killed");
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
    let companion = Path::new(env!("CARGO_BIN_EXE_nomo-desktop"));
    assert_eq!(
        nomo::desktop::engine_beside(companion).as_deref(),
        Some(Path::new(env!("CARGO_BIN_EXE_nomo")))
    );
}
