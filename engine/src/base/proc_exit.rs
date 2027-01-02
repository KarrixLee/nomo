//! "Tell me when this process exits", without asking again and again: the kernel wakes one waiting thread.
//! macOS: kqueue `EVFILT_PROC`. Linux: a pidfd. Elsewhere, and when the kernel refuses, nothing is ever told:
//! a caller keeps whatever other end it has.

use super::procs::Pid;

/// Call `then` (from another thread) once `pid` has exited; at once when it already has. The thread lives as
/// long as the wait: only for a process that ends by itself, such as a hook.
pub fn on_exit(pid: Pid, then: impl FnOnce() + Send + 'static) {
    // Best effort: with no thread to spare nobody is told.
    let _ = std::thread::Builder::new()
        .name("nomo-proc-exit".to_owned())
        .spawn(move || {
            if wait(pid) {
                then();
            }
        });
}

#[cfg(target_os = "macos")]
const INTERRUPTIONS_MAX: usize = 64;

/// `true` once `pid` is gone; `false` when that cannot be waited for.
#[cfg(target_os = "macos")]
fn wait(pid: Pid) -> bool {
    use kqueue::{EventFilter, FilterFlag};
    let Ok(raw) = i32::try_from(pid.0) else {
        return false;
    };
    let Ok(mut kq) = kqueue::Watcher::new() else {
        return false;
    };
    if kq
        .add_pid(raw, EventFilter::EVFILT_PROC, FilterFlag::NOTE_EXIT)
        .is_err()
        || kq.watch().is_err()
    {
        // The kernel takes no watch on a process that is not there.
        return !super::procs::alive(pid);
    }
    // One watch, one kind of event: whatever wakes this is the exit, or a signal that broke the wait.
    for _ in 0..INTERRUPTIONS_MAX {
        match kq.poll_forever(None) {
            Some(event) if event.is_err() && super::procs::alive(pid) => {}
            Some(_) => return true,
            None => return false,
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn wait(pid: Pid) -> bool {
    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::process::{Pid as RawPid, PidfdFlags, pidfd_open};
    let Some(raw) = i32::try_from(pid.0).ok().and_then(RawPid::from_raw) else {
        return false;
    };
    let Ok(fd) = pidfd_open(raw, PidfdFlags::empty()) else {
        return !super::procs::alive(pid);
    };
    loop {
        match poll(&mut [PollFd::new(&fd, PollFlags::IN)], None) {
            Ok(_) => return true,
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return false,
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn wait(_pid: Pid) -> bool {
    false
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn an_exit_is_told_once_it_happens_and_at_once_when_it_already_has() {
        let mut child = std::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = Pid(child.id());
        let (tx, rx) = std::sync::mpsc::channel();
        let again = tx.clone();
        on_exit(pid, move || tx.send(()).unwrap());
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        drop(child.stdin.take());
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
        child.wait().unwrap();
        on_exit(pid, move || again.send(()).unwrap());
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
    }
}
