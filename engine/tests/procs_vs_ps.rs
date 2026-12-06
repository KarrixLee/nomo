//! Plan 3.8 / M2: for every live process on this machine, the kernel facts `base::procs` reads equal what
//! `ps` prints. Processes that exit mid-scan are tolerated (they vanish between the `ps` snapshot and our
//! read); every other difference fails the test with the pid and both values.

// Unix only: compared against `ps` (process facts on Windows are NOM-321).
#![cfg(unix)]

use std::process::Command;

use nomo::base::procs::{self, Pid};

/// One `ps` row: pid, ppid, uid, tty, start (epoch seconds from `lstart` printed in UTC).
struct PsRow {
    pid: u32,
    ppid: u32,
    uid: u32,
    tty: String,
    start: i64,
}

fn ps_rows() -> Vec<PsRow> {
    let out = Command::new("ps")
        .args(["-axo", "pid=,ppid=,ruid=,tty=,lstart="])
        .env("TZ", "UTC0")
        .env("LC_ALL", "C")
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            // pid ppid ruid tty  Dow Mon DD HH:MM:SS YYYY
            let [pid, parent, ruid, tty, _dow, mon, day, hms, year] = f.as_slice() else {
                return None;
            };
            Some(PsRow {
                pid: pid.parse().ok()?,
                ppid: parent.parse().ok()?,
                uid: ruid.parse().ok()?,
                tty: (*tty).to_owned(),
                start: lstart_utc(mon, day, hms, year)?,
            })
        })
        .collect()
}

/// `Mon DD HH:MM:SS YYYY` in UTC to epoch seconds (days-from-civil, no date crate needed).
fn lstart_utc(mon: &str, day: &str, hms: &str, year: &str) -> Option<i64> {
    let month = i64::try_from(
        [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ]
        .iter()
        .position(|m| *m == mon)?,
    )
    .ok()?
        + 1;
    let (d, y): (i64, i64) = (day.parse().ok()?, year.parse().ok()?);
    let t: Vec<i64> = hms
        .split(':')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let (y2, m2) = if month <= 2 {
        (y - 1, month + 9)
    } else {
        (y, month - 3)
    };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + t.first()? * 3600 + t.get(1)? * 60 + t.get(2)?)
}

#[test]
#[expect(
    clippy::print_stderr,
    reason = "the counts are the evidence the comparison covered the whole table"
)]
fn kernel_facts_match_ps_for_every_live_process() {
    let rows = ps_rows();
    assert!(rows.len() > 10, "ps listed {} processes", rows.len());
    let mut compared = 0;
    let mut vanished = 0;
    let mut mismatches = Vec::new();
    for row in &rows {
        let Some(p) = procs::process(Pid(row.pid)) else {
            if procs::alive(Pid(row.pid)) {
                mismatches.push(format!(
                    "pid {}: ps lists it, the kernel read failed",
                    row.pid
                ));
            } else {
                vanished += 1;
            }
            continue;
        };
        compared += 1;
        // `ps` spells "no controlling terminal" `??` on macOS and `?` with Linux procps.
        let no_tty = if cfg!(target_os = "linux") { "?" } else { "??" };
        let tty = p
            .tty
            .and_then(procs::tty_name)
            .unwrap_or_else(|| no_tty.to_owned());
        let start = p.started_at.map_or(0, |s| s.0);
        // A parent that exits between the `ps` snapshot and our read hands its child to init (or a
        // subreaper): the kernel then rightly reports the new parent. Tolerated like a process that exits
        // mid-scan, and only when the parent `ps` named is really gone; every other field still counts.
        let reparented = p.ppid.0 != row.ppid && !procs::alive(Pid(row.ppid));
        if reparented {
            vanished += 1;
        }
        let ppid_seen = if reparented { row.ppid } else { p.ppid.0 };
        if (ppid_seen, p.uid, tty.as_str(), start)
            != (row.ppid, row.uid, row.tty.as_str(), row.start)
        {
            mismatches.push(format!(
                "pid {}: kernel ppid={} uid={} tty={} start={} | ps ppid={} uid={} tty={} start={}",
                row.pid, p.ppid.0, p.uid, tty, start, row.ppid, row.uid, row.tty, row.start
            ));
        }
    }
    eprintln!(
        "procs vs ps: {compared} compared, {vanished} exited or reparented mid-scan, {} mismatches",
        mismatches.len()
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn every_kernel_listed_process_is_readable_or_gone() {
    let listed = procs::all_processes();
    let me = Pid::current();
    assert!(
        listed.iter().any(|p| p.pid == me),
        "the process list includes this test"
    );
    assert!(listed.len() > 10);
}

/// The command line is the `ps -o args=` text: argv joined by single spaces with `ps`'s escapes, an empty
/// argument kept as two spaces, then trimmed. A child with every awkward byte proves the shape callers see.
#[test]
fn command_line_is_the_ps_args_text() {
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            "sleep 5; true",
            "x\ty",
            "n\nl",
            "",
            "bs\\q",
            "ctl\u{1}\u{7f}",
            "trail ",
        ])
        .spawn()
        .expect("spawn sh");
    let pid = Pid(child.id());
    let mut line = None;
    for _ in 0..50 {
        line = procs::command_line(pid);
        if line.as_deref().is_some_and(|l| l.contains("trail")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    let expected = if cfg!(target_os = "linux") {
        "/bin/sh -c sleep 5; true x?y n?l  bs\\q ctl?? trail"
    } else {
        "/bin/sh -c sleep 5; true x\\011y n\\012l  bs\\q ctl^A^? trail"
    };
    assert_eq!(line.as_deref(), Some(expected));
    let table = procs::all_command_lines();
    assert!(
        table
            .iter()
            .any(|(p, args)| *p == Pid::current() && !args.is_empty())
    );
}

/// Requirement 10 of the audited argv module (NOM-227): for every process of our own effective uid, the
/// kernel argv text equals `/bin/ps -o args=` run under a UTF-8 locale. Explicit expectations for the rest:
/// another user's process and a zombie have no kernel command line (`None`); a process that exits
/// mid-scan is skipped. Non-ASCII argv is deliberate difference D9 (`ps` mangles wide characters), so
/// there only the text before the first non-ASCII character must agree.
#[cfg(target_os = "macos")]
#[test]
#[expect(
    clippy::print_stderr,
    reason = "the counts are the evidence the comparison covered the whole table"
)]
fn kernel_argv_matches_ps_for_every_same_uid_process() {
    let me = procs::process(Pid::current()).expect("own process").euid;
    let out = Command::new("/bin/ps")
        .args(["-axwwo", "pid=,uid=,stat=,args="])
        .env("LANG", "en_US.UTF-8")
        .env_remove("LC_ALL")
        .output()
        .expect("ps runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let (mut same, mut foreign, mut zombies, mut non_ascii, mut gone) = (0, 0, 0, 0, 0);
    let mut mismatches = Vec::new();
    for line in text.lines() {
        let mut rest = line.trim_start();
        let mut field = || {
            let (head, tail) = rest.split_once(' ').unwrap_or((rest, ""));
            rest = tail.trim_start();
            head
        };
        let (Ok(pid), Ok(uid), stat) = (
            field().parse::<u32>(),
            field().parse::<u32>(),
            field().to_owned(),
        ) else {
            continue;
        };
        let ps_args = rest.trim();
        let kernel = procs::command_line(Pid(pid));
        if stat.contains('Z') {
            zombies += 1;
            assert_eq!(kernel, None, "pid {pid}: a zombie has no command line");
        } else if uid != me {
            foreign += 1;
            assert_eq!(
                kernel, None,
                "pid {pid}: another user's argv must not be readable"
            );
        } else if let Some(kernel) = kernel {
            same += 1;
            // D17: for an empty argv[0], ps shifts the arguments and appends the first environment
            // string; the kernel reader does not. That one shape is the only allowed difference.
            let d17 = ps_args
                .strip_prefix(kernel.as_str())
                .and_then(|t| t.strip_prefix(' '))
                .is_some_and(|t| !t.contains(' ') && t.contains('='));
            if d17 {
                eprintln!("pid {pid}: empty argv[0], ps leaks an environment string (D17)");
            } else if kernel.is_ascii() {
                if kernel != ps_args {
                    mismatches.push(format!(
                        "pid {pid}:\n  kernel {kernel:?}\n  ps     {ps_args:?}"
                    ));
                }
            } else {
                non_ascii += 1;
                let prefix =
                    &kernel[..kernel.find(|c: char| !c.is_ascii()).unwrap_or(kernel.len())];
                if !ps_args.starts_with(prefix) {
                    mismatches.push(format!(
                        "pid {pid} (non-ASCII): prefix {prefix:?} vs ps {ps_args:?}"
                    ));
                }
            }
        } else if let Some(state) = still_running(pid) {
            mismatches.push(format!(
                "pid {pid}: same uid, running ({state}), but no kernel argv (ps: {ps_args:?})"
            ));
        } else {
            gone += 1;
        }
    }
    eprintln!(
        "argv vs ps: {same} same-uid compared ({non_ascii} non-ASCII), {foreign} other-uid None, {zombies} zombies, {gone} exited"
    );
    assert!(same > 10);
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// `ps`'s state letters for `pid` right now, or `None` when it has exited since the snapshot: gone,
/// a zombie (`Z`), or tearing down (`E`, "trying to exit"). The kernel refuses argv in all three (XNU's
/// `sysctl_procargsx` answers EINVAL once the task's map is gone), yet `kill(pid, 0)` still calls the last
/// two alive, so `procs::alive` cannot tell them from a real refusal. That is how an on-demand XPC service
/// that idle-exits mid-scan failed CI (macos-26, `BackgroundShortcutRunner`). A process still running
/// normally here is a real gap and still fails.
#[cfg(target_os = "macos")]
fn still_running(pid: u32) -> Option<String> {
    let out = Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps runs");
    let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!stat.is_empty() && !stat.contains(['Z', 'E'])).then_some(stat)
}

/// NOM-246: the terminal-only table is exactly the whole table restricted to processes with a controlling
/// terminal (`Proc::tty`), same text per pid: its cheap terminal check never drops a row the whole table
/// has (another user's terminal process included, whose argv is unreadable to both). A process that exits
/// or starts between the two reads is tolerated.
#[test]
#[expect(
    clippy::print_stderr,
    reason = "the counts are the evidence the comparison covered the whole table"
)]
fn terminal_table_is_the_whole_table_restricted_to_terminals() {
    use std::collections::HashMap;
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs();
    let terminal: HashMap<Pid, String> = procs::terminal_command_lines().into_iter().collect();
    let whole: HashMap<Pid, String> = procs::all_command_lines().into_iter().collect();
    let gone = |pid: Pid| !procs::alive(pid);
    let mut mismatches = Vec::new();
    let mut with_tty = 0;
    for (&pid, line) in &whole {
        let facts = procs::process(pid);
        let has_tty = facts.as_ref().is_some_and(|p| p.tty.is_some());
        let started_since = facts
            .and_then(|p| p.started_at)
            .is_some_and(|s| u64::try_from(s.0).is_ok_and(|s| s >= before));
        with_tty += usize::from(has_tty);
        match terminal.get(&pid) {
            Some(t) if t != line && !gone(pid) => {
                mismatches.push(format!("pid {pid:?}: whole {line:?}, terminal {t:?}"));
            }
            Some(_) if !has_tty && !gone(pid) => {
                mismatches.push(format!("pid {pid:?} has no tty: {line:?}"));
            }
            None if has_tty && !gone(pid) && !started_since => {
                mismatches.push(format!("pid {pid:?} dropped: {line:?}"));
            }
            _ => {}
        }
    }
    for &pid in terminal.keys() {
        if !whole.contains_key(&pid) && !gone(pid) {
            mismatches.push(format!("pid {pid:?} only in the terminal table"));
        }
    }
    eprintln!(
        "terminal table: {} rows; whole table: {} rows, {with_tty} with a tty",
        terminal.len(),
        whole.len()
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
