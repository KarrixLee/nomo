//! BS-AD-27 (run 49015467999, macos-15-intel): a live pty must keep its name while other ptys close. A
//! `/dev` listing comes in batches that devfs resumes at a byte offset from the head of its node list, so a
//! node removed earlier in the list between two batches hides the next entry from a scan. This test puts a
//! fresh pty at every position past the batch boundaries (one more pty held each round) while 30 older
//! ptys close, and asks `procs::tty_name` for it again and again. With the directory scan alone this
//! failed 5 runs of 5 on the owner's Mac (8 to 13 misses each); a pty must now never be missed.
//!
//! Its own test binary: the churn would make `ps` itself print `??` for other processes' terminals, which
//! `procs_vs_ps.rs` running alongside would report as a mismatch.

#![cfg(target_os = "macos")]

use std::fs::{File, OpenOptions};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nomo::base::procs::{self, TtyDev};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};

/// A pseudo-terminal pair (its `/dev/ttysNNN` node lives while both ends are open) and its device number.
struct Pty {
    _primary: OwnedFd,
    _replica: File,
    dev: TtyDev,
}

fn pty() -> Pty {
    let primary = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("openpt");
    grantpt(&primary).expect("grantpt");
    unlockpt(&primary).expect("unlockpt");
    let name = ptsname(&primary, Vec::new()).expect("ptsname");
    let replica = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(name.to_str().expect("utf-8 pty name"))
        .expect("open the replica");
    let rdev = replica.metadata().expect("replica metadata").rdev();
    Pty {
        _primary: primary,
        _replica: replica,
        dev: TtyDev(i64::try_from(rdev).expect("a pty's dev_t fits")),
    }
}

#[test]
fn a_live_pty_is_named_while_older_ptys_close() {
    let mut held = Vec::new();
    let mut misses = 0;
    for _ in 0..200 {
        let older: Vec<Pty> = (0..30).map(|_| pty()).collect();
        let target = pty();
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                for p in older {
                    drop(p);
                    std::thread::sleep(Duration::from_micros(30));
                }
                done.store(true, Ordering::Release);
            });
            while !done.load(Ordering::Acquire) {
                misses += usize::from(procs::tty_name(target.dev).is_none());
            }
        });
        held.push(pty());
    }
    assert_eq!(misses, 0, "a live pty went unnamed {misses} times");
}
