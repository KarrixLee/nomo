//! Linux process facts, all from the kernel: `/proc/<pid>/{stat,cmdline,cwd,fd}`.
//!
//! Not exercised on the owner's Mac; Linux CI runs the same `ps` comparison (`tests/procs_vs_ps.rs`). Known
//! differences from macOS, by design of the platforms: `ps` prints no tty as `?`, terminal names are
//! `pts/N`, and procps replaces control characters in arguments with `?` instead of escaping them.

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use super::{Pid, Proc, TtyDev};
use crate::base::clock::UnixSeconds;

/// `sysconf(_SC_CLK_TCK)`: 100 on every Linux the engine supports (`x86_64` and arm64 both fix `USER_HZ`
/// at 100); reading it would need libc.
const CLOCK_TICKS_PER_SECOND: u64 = 100;
/// `/proc/<pid>/cmdline` is bounded by the kernel's argument limit; this caps what we read anyway.
const CMDLINE_READ_LIMIT: usize = 1 << 20;

pub(super) fn all_pids() -> Vec<Pid> {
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
    let dir = PathBuf::from(format!("/proc/{}", pid.0));
    let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
    let uid = std::fs::metadata(&dir).ok()?.uid();
    // `pid (comm) state ppid pgrp session tty_nr …`: comm may hold spaces and `)`, so split after the
    // LAST `)`.
    let after = stat.get(stat.rfind(')')? + 1..)?;
    let fields: Vec<&str> = after.split_whitespace().collect();
    let state = *fields.first()?;
    let parent: u32 = fields.get(1)?.parse().ok()?;
    let tty_nr: i64 = fields.get(4)?.parse().ok()?;
    let start_ticks: u64 = fields.get(19)?.parse().ok()?;
    let started_at = boot_time()
        .and_then(|b| i64::try_from(b + start_ticks / CLOCK_TICKS_PER_SECOND).ok())
        .map(UnixSeconds);
    Some(Proc {
        pid,
        ppid: Pid(parent),
        tty: (tty_nr != 0).then_some(TtyDev(tty_nr)),
        started_at,
        uid,
        zombie: state == "Z",
    })
}

/// argv from `/proc/<pid>/cmdline`, joined like procps `ps -o args=` (control characters become `?`).
/// Empty (a kernel thread or a zombie) reads as unavailable.
pub(super) fn command_line(pid: Pid) -> Option<String> {
    let raw = crate::base::fsx::read_limited(
        &PathBuf::from(format!("/proc/{}/cmdline", pid.0)),
        CMDLINE_READ_LIMIT,
    )
    .ok()?;
    let bytes = raw.as_bytes();
    let trimmed = bytes.strip_suffix(b"\0").unwrap_or(bytes);
    if trimmed.is_empty() {
        return None;
    }
    let cleaned: Vec<u8> = trimmed
        .iter()
        .map(|&b| {
            if b == 0 {
                b' '
            } else if b < 0x20 || b == 0x7f {
                b'?'
            } else {
                b
            }
        })
        .collect();
    Some(String::from_utf8_lossy(&cleaned).into_owned())
}

pub(super) fn all_command_lines() -> Vec<(Pid, String)> {
    all_pids()
        .into_iter()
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
