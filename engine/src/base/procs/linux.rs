//! Linux process facts, all from the kernel: `/proc/<pid>/{stat,cmdline,cwd,fd}`.
//!
//! Not exercised on the owner's Mac; Linux CI runs the same `ps` comparison (`tests/procs_vs_ps.rs`). Known
//! differences from macOS, by design of the platforms: `ps` prints no tty as `?`, terminal names are
//! `pts/N`, and procps replaces control characters in arguments with `?` instead of escaping them.

use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use super::{Pid, Proc, TtyDev};
use crate::base::clock::UnixSeconds;

/// `sysconf(_SC_CLK_TCK)`: 100 on every Linux the engine supports (`x86_64` and arm64 both fix `USER_HZ`
/// at 100); reading it would need libc.
const CLOCK_TICKS_PER_SECOND: u64 = 100;
/// `/proc/<pid>/cmdline` is bounded by the kernel's argument limit; this caps what we read anyway.
const CMDLINE_READ_LIMIT: usize = 1 << 20;

fn all_pids() -> Vec<Pid> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|p| *p > 0)
        .map(Pid)
        .collect()
}

/// Seconds since the epoch at boot (`btime` in `/proc/stat`).
fn boot_time() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    stat.lines()
        .find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())
}

pub(super) fn process(pid: Pid) -> Option<Proc> {
    process_at(pid, boot_time())
}

/// The whole table, with `btime` read once for the scan instead of once per process.
pub(super) fn all_processes() -> Vec<Proc> {
    let boot = boot_time();
    all_pids()
        .into_iter()
        .filter_map(|pid| process_at(pid, boot))
        .collect()
}

fn process_at(pid: Pid, boot: Option<u64>) -> Option<Proc> {
    let dir = PathBuf::from(format!("/proc/{}", pid.0));
    let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
    // Real and effective uid from `status` (the directory's owner is the EFFECTIVE uid of a setuid
    // process, not the real one `ps -o ruid=` prints).
    let (uid, euid) = super::status_uids(&std::fs::read_to_string(dir.join("status")).ok()?)?;
    let fields = stat_fields(&stat)?;
    let state = *fields.first()?;
    let parent: u32 = fields.get(1)?.parse().ok()?;
    let tty_nr = stat_tty_nr(&fields)?;
    let start_ticks: u64 = fields.get(19)?.parse().ok()?;
    let started_at = boot
        .and_then(|b| i64::try_from(b + start_ticks / CLOCK_TICKS_PER_SECOND).ok())
        .map(UnixSeconds);
    Some(Proc {
        pid,
        ppid: Pid(parent),
        tty: (tty_nr != 0).then_some(TtyDev(tty_nr)),
        started_at,
        uid,
        euid,
        zombie: state == "Z",
    })
}

/// The fields of `/proc/<pid>/stat` after `comm`: `pid (comm) state ppid pgrp session tty_nr …`, where comm
/// may hold spaces and `)`, so the split is after the LAST `)`.
fn stat_fields(stat: &str) -> Option<Vec<&str>> {
    Some(
        stat.get(stat.rfind(')')? + 1..)?
            .split_whitespace()
            .collect(),
    )
}

fn stat_tty_nr(fields: &[&str]) -> Option<i64> {
    fields.get(4)?.parse().ok()
}

/// Whether `pid` has a controlling terminal (`tty_nr`, what [`Proc::tty`] reports), from `stat` alone.
fn has_terminal(pid: Pid) -> bool {
    std::fs::read_to_string(format!("/proc/{}/stat", pid.0))
        .ok()
        .and_then(|stat| stat_tty_nr(&stat_fields(&stat)?))
        .is_some_and(|tty| tty != 0)
}

/// argv from `/proc/<pid>/cmdline` (at most [`CMDLINE_READ_LIMIT`] bytes), joined like procps.
pub(super) fn command_line(pid: Pid) -> Option<String> {
    let file = std::fs::File::open(format!("/proc/{}/cmdline", pid.0)).ok()?;
    let mut raw = Vec::new();
    file.take(CMDLINE_READ_LIMIT as u64)
        .read_to_end(&mut raw)
        .ok()?;
    super::cmdline_text(&raw)
}

pub(super) fn all_command_lines() -> Vec<(Pid, String)> {
    all_pids()
        .into_iter()
        .filter_map(|pid| Some((pid, command_line(pid)?)))
        .collect()
}

/// The command lines of the processes with a controlling terminal: `stat` first, `cmdline` only for those.
pub(super) fn terminal_command_lines() -> Vec<(Pid, String)> {
    all_pids()
        .into_iter()
        .filter(|pid| has_terminal(*pid))
        .filter_map(|pid| Some((pid, command_line(pid)?)))
        .collect()
}

pub(super) fn cwd(pid: Pid) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{}/cwd", pid.0)).ok()
}

/// Open files by path (sockets, pipes and anonymous inodes have no path and are skipped).
pub(super) fn open_files(pid: Pid) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(format!("/proc/{}/fd", pid.0)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter(|p| p.as_os_str().as_bytes().first() == Some(&b'/'))
        .collect()
}

/// procps' names: `pts/N` for the pseudo-terminal majors 136–143, `ttyN`/`ttySN` for major 4.
pub(super) fn tty_name(dev: TtyDev) -> Option<String> {
    let major = (dev.0 >> 8) & 0xfff;
    let minor = (dev.0 & 0xff) | ((dev.0 >> 12) & 0xfff00);
    match major {
        136..=143 => Some(format!("pts/{}", (major - 136) * 256 + minor)),
        4 if minor < 64 => Some(format!("tty{minor}")),
        4 => Some(format!("ttyS{}", minor - 64)),
        _ => None,
    }
}
