//! macOS process facts: `sysctl(KERN_PROC_PID)` and `proc_pidinfo` through `libproc`, argv through the one
//! audited `sysctl(KERN_PROCARGS2)` call in `macos_argv.rs`. No child process anywhere.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use libproc::bsd_info::BSDInfo;
use libproc::file_info::{ListFDs, PIDFDInfo, PIDFDInfoFlavor, ProcFDType, pidfdinfo};
use libproc::proc_pid::{PIDInfo, PidInfoFlavor, kproc_info_raw, listpidinfo, pidinfo};
use libproc::processes::{ProcFilter, pids_by_type};

use super::macos_argv::{ARGS_TEXT_MAX, ArgvReader};
use super::{Pid, Proc, TtyDev};
use crate::base::clock::UnixSeconds;

/// `struct proc`'s zombie state (`SZOMB` in `<sys/proc.h>`).
const SZOMB: i8 = 5;
/// `NODEV`: no controlling terminal.
const NODEV: i32 = -1;

pub(super) fn all_processes() -> Vec<Proc> {
    all_pids().into_iter().filter_map(process).collect()
}

fn all_pids() -> Vec<Pid> {
    pids_by_type(ProcFilter::All)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| *p > 0)
        .map(Pid)
        .collect()
}

/// `sysctl(KERN_PROC_PID)`: readable for every user's process without privileges, exactly the source
/// `ps` reads parent, terminal and start time from.
pub(super) fn process(pid: Pid) -> Option<Proc> {
    let raw = kproc_info_raw(i32::try_from(pid.0).ok()?).ok()?;
    let kp = &raw.kp_proc;
    let ep = &raw.kp_eproc;
    // An empty slot comes back as success with a zeroed record; only a matching pid is a real answer.
    if u32::try_from(kp.p_pid).ok()? != pid.0 {
        return None;
    }
    Some(Proc {
        pid,
        ppid: Pid(u32::try_from(ep.e_ppid).unwrap_or(0)),
        tty: (ep.e_tdev != NODEV).then_some(TtyDev(i64::from(ep.e_tdev))),
        // `kp_proc.p_un` is the `p_starttime` timeval in a KERN_PROC answer.
        started_at: (kp.p_un.tv_sec > 0).then_some(UnixSeconds(kp.p_un.tv_sec)),
        uid: ep.e_pcred.p_ruid,
        euid: ep.e_ucred.cr_uid,
        zombie: kp.p_stat == SZOMB,
    })
}

/// argv as `ps -o args= -p <pid>` prints it, from the kernel (`macos_argv.rs`): `None` for another user's
/// process, a zombie or a gone pid.
pub(super) fn command_line(pid: Pid) -> Option<String> {
    ArgvReader::new().command_line(pid, ARGS_TEXT_MAX)
}

/// The whole table's text budget: past it, each further command line is cut to
/// [`ARGS_TEXT_MAX_OVER_BUDGET`], so one scan's memory stays bounded however many processes run.
pub const TABLE_TEXT_BUDGET: usize = 32 * 1024 * 1024;
pub const ARGS_TEXT_MAX_OVER_BUDGET: usize = 4096;

/// Every readable process's command line in one pass, one reused 1 MiB buffer for the whole scan.
pub(super) fn all_command_lines() -> Vec<(Pid, String)> {
    command_lines_of(all_pids())
}

/// The command lines of the processes with a controlling terminal. The terminal is the cheap fact
/// (`proc_pidinfo(PROC_PIDTBSDINFO)`, ~0.45 µs) where `KERN_PROC_PID` costs ~12 µs and an argv read about as
/// much. Measured on the owner's Mac (NOM-246): 44 of ~1,190 processes have a terminal, and the scan drops
/// from ~14.6 ms to ~0.8 ms. A process whose BSD info cannot be read is gone, or another user's, whose argv
/// the kernel refuses a non-root caller anyway; `tests/procs_vs_ps.rs` checks this table against the whole
/// one, row for row.
pub(super) fn terminal_command_lines() -> Vec<(Pid, String)> {
    command_lines_of(all_pids().into_iter().filter(|pid| has_terminal(*pid)))
}

/// `BSDInfo`'s `e_tdev` is unsigned: `NODEV` (-1) arrives as all ones.
const NODEV_UNSIGNED: u32 = u32::MAX;

/// Whether `pid` has a controlling terminal: the same `P_CONTROLT` + session-tty fact `KERN_PROC_PID`
/// reports as `e_tdev` (`Proc::tty`), read through the cheaper `proc_pidinfo` call.
fn has_terminal(pid: Pid) -> bool {
    i32::try_from(pid.0)
        .ok()
        .and_then(|p| pidinfo::<BSDInfo>(p, 0).ok())
        .is_some_and(|info| info.e_tdev != NODEV_UNSIGNED)
}

/// The readable command lines of `pids`, one reused buffer, the whole list bounded by [`TABLE_TEXT_BUDGET`].
fn command_lines_of(pids: impl IntoIterator<Item = Pid>) -> Vec<(Pid, String)> {
    let mut reader = ArgvReader::new();
    let mut total = 0usize;
    pids.into_iter()
        .filter_map(|pid| {
            let cap = if total > TABLE_TEXT_BUDGET {
                ARGS_TEXT_MAX_OVER_BUDGET
            } else {
                ARGS_TEXT_MAX
            };
            let line = reader.command_line(pid, cap)?;
            total += line.len();
            Some((pid, line))
        })
        .collect()
}

/// `struct vnode_info_path` from `<sys/proc_info.h>`: a 152-byte `vnode_info`, then the path. Only the
/// path is read, so the info part is opaque bytes; the sizes are what the kernel checks.
#[repr(C)]
struct VnodeInfoPath {
    _info: [u8; 152],
    path: [u8; 1024],
}

/// `struct proc_vnodepathinfo` (`PROC_PIDVNODEPATHINFO`): the current and root directories.
#[repr(C)]
struct VnodePathInfo {
    cdir: VnodeInfoPath,
    _rdir: VnodeInfoPath,
}

impl PIDInfo for VnodePathInfo {
    fn flavor() -> PidInfoFlavor {
        PidInfoFlavor::VNodePathInfo
    }
}

/// `struct vnode_fdinfowithpath` (`PROC_PIDFDVNODEPATHINFO`): a 24-byte `proc_fileinfo`, then a
/// `vnode_info_path`.
#[repr(C)]
struct VnodeFdInfoWithPath {
    _fileinfo: [u8; 24],
    vip: VnodeInfoPath,
}

impl Default for VnodeFdInfoWithPath {
    fn default() -> Self {
        Self {
            _fileinfo: [0; 24],
            vip: VnodeInfoPath {
                _info: [0; 152],
                path: [0; 1024],
            },
        }
    }
}

impl PIDFDInfo for VnodeFdInfoWithPath {
    fn flavor() -> PIDFDInfoFlavor {
        PIDFDInfoFlavor::VNodePathInfo
    }
}

/// The path in a kernel `char[MAXPATHLEN]`, up to its NUL; `None` when empty.
fn c_path(bytes: &[u8]) -> Option<PathBuf> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let path = bytes.get(..end)?;
    (!path.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(path)))
}

pub(super) fn cwd(pid: Pid) -> Option<PathBuf> {
    let info = pidinfo::<VnodePathInfo>(i32::try_from(pid.0).ok()?, 0).ok()?;
    c_path(&info.cdir.path)
}

/// Open vnode file descriptors with a path. Bounded by the process's own descriptor count (and 65,536 at
/// most) so a hostile process cannot make the reader allocate without limit.
pub(super) fn open_files(pid: Pid) -> Vec<PathBuf> {
    let Ok(pid) = i32::try_from(pid.0) else {
        return Vec::new();
    };
    let Ok(bsd) = pidinfo::<BSDInfo>(pid, 0) else {
        return Vec::new();
    };
    let max = usize::try_from(bsd.pbi_nfiles).unwrap_or(0).min(65_536);
    let Ok(fds) = listpidinfo::<ListFDs>(pid, max) else {
        return Vec::new();
    };
    fds.iter()
        .filter(|fd| matches!(ProcFDType::from(fd.proc_fdtype), ProcFDType::VNode))
        .filter_map(|fd| pidfdinfo::<VnodeFdInfoWithPath>(pid, fd.proc_fd).ok())
        .filter_map(|info| c_path(&info.vip.path))
        .collect()
}

/// `devname(dev, S_IFCHR)` without libc: the `/dev` character device whose device number matches,
/// preferring `tty*` names (what `ps` prints) over aliases.
///
/// A pseudo-terminal (every terminal window, tmux pane and `script` run) is looked up by its own name
/// first, one `lstat`, and the directory is scanned only for anything else. The scan alone can miss a LIVE
/// pty: a `/dev` listing comes in `getdirentries64` batches, devfs resumes each batch at a byte offset
/// counted from the head of its node list (xnu `devfs_readdir`), and a pty closing anywhere earlier in the
/// list between two batches shifts that offset past the next entry. With other terminals closing, a
/// session's TUI then read as terminal-less and dropped out of discovery and "Open on Mac" (BS-AD-27 on
/// macos-15-intel, run 49015467999: both scans of one sweep missed the newest pty).
pub(super) fn tty_name(dev: TtyDev) -> Option<String> {
    let wanted = u64::try_from(dev.0).ok()?;
    // xnu names a pty replica `ttys%03d` after its minor (the low 24 bits of a `dev_t`); the device number
    // check keeps any other device that happens to carry that name from answering.
    let pty = format!("ttys{:03}", wanted & 0x00ff_ffff);
    if std::fs::symlink_metadata(Path::new("/dev").join(&pty))
        .is_ok_and(|meta| meta.file_type().is_char_device() && meta.rdev() == wanted)
    {
        return Some(pty);
    }
    let mut fallback = None;
    for entry in std::fs::read_dir("/dev").ok()?.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.file_type().is_char_device() || meta.rdev() != wanted {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("tty") {
            return Some(name);
        }
        fallback.get_or_insert(name);
    }
    fallback
}
