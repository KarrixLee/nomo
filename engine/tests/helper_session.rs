//! The helper runs in its own session (plan 3.5 step 9, Node's `detached: true`): `ensure_helper` spawns it
//! as a plain child that is NOT a process-group leader, so the helper's first action, `setsid()`, succeeds
//! and the helper leads a new session and group (sid == pgid == pid). Checked with a stand-in that does
//! exactly what the `cc-watchdog` entry does first, spawned through the same function.

// Unix only: sessions and process groups do not exist on Windows (the helper there is NOM-328).
#![cfg(unix)]

use std::path::Path;
use std::time::{Duration, Instant};

use nomo::helper::ownership::spawn_detached;

mod support;

#[test]
fn a_spawned_helper_leads_its_own_session() {
    let mut child = spawn_detached(
        Path::new("/usr/bin/perl"),
        &["-MPOSIX", "-e", "POSIX::setsid() or exit 3; sleep 5"],
    )
    .expect("spawn");
    let pid = rustix::process::Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
    let me = rustix::process::getsid(None).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let sid = loop {
        let sid = rustix::process::getsid(Some(pid)).unwrap();
        if sid == pid || Instant::now() > deadline || child.try_wait().unwrap().is_some() {
            break sid;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let group = rustix::process::getpgid(Some(pid)).unwrap();
    let _ = child.kill();
    let _ = child.wait();
    assert_ne!(me, pid);
    assert_eq!(
        sid, pid,
        "setsid succeeded: the spawn did not make the child a group leader"
    );
    assert_eq!(group, pid, "and it leads its own process group");
}

/// In a throwaway, unpaired HOME: on a paired Mac the inherited environment made this a real helper on the
/// real state folder (it took over the live pairing, 2026-12-08), and `output()` waited on it.
#[test]
fn the_helper_entry_exits_zero_in_silence() {
    let sandbox = support::Sandbox::new("helper-silence");
    let out = sandbox.nomo().arg("cc-watchdog").output().expect("run");
    assert_eq!(
        (out.status.code(), out.stdout.len(), out.stderr.len()),
        (Some(0), 0, 0)
    );
}
