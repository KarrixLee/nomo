//! macOS process facts: `sysctl(KERN_PROC_PID)` and `proc_pidinfo` through `libproc`, and argv through
//! `/bin/ps` (the one exception, explained on [`command_line`]).

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use libproc::bsd_info::BSDInfo;
use libproc::file_info::{ListFDs, PIDFDInfo, PIDFDInfoFlavor, ProcFDType, pidfdinfo};
use libproc::proc_pid::{PIDInfo, PidInfoFlavor, kproc_info_raw, listpidinfo, pidinfo};
use libproc::processes::{ProcFilter, pids_by_type};

use super::{Pid, Proc, TtyDev};
use crate::base::clock::UnixSeconds;

/// `struct proc`'s zombie state (`SZOMB` in `<sys/proc.h>`).
const SZOMB: i8 = 5;
/// `NODEV`: no controlling terminal.
const NODEV: i32 = -1;

pub(super) fn all_pids() -> Vec<Pid> {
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
        zombie: kp.p_stat == SZOMB,
    })
}

/// argv as `ps -o args= -p <pid>` prints it, from `/bin/ps` itself.
///
/// WHY NOT THE KERNEL (plan D2 is not met for this one fact, decision for the owner): the only kernel
/// interface for another process's argv is `sysctl(KERN_PROCARGS2)`, and no vetted crate exposes it
/// safely. `libproc` has no argv call; the `sysctl` crate refuses the pid-suffixed OID (its `oidfmt` step
/// fails with ENOENT); `sysinfo` reads it but drops empty arguments and then takes ENVIRONMENT strings
/// as arguments (seen live: 1Password runs with an empty argv element), which would put possible secrets
/// into records and traces. Reading it ourselves needs `unsafe`, which the owner rules out. So argv stays
/// where TypeScript reads it: the system `ps` (absolute path, so no `PATH` dependence; setuid, so it reads
/// every user's processes like TypeScript did; same locale handling, so byte-identical output).
pub(super) fn command_line(pid: Pid) -> Option<String> {
    let out = Command::new("/bin/ps")
        .args(["-o", "args=", "-p", &pid.0.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Every process's command line in one `ps` pass (`ps -axo pid=,args=`).
pub(super) fn all_command_lines() -> Vec<(Pid, String)> {
    let Ok(out) = Command::new("/bin/ps")
        .args(["-axwwo", "pid=,args="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (pid, args) = line.split_once(' ').unwrap_or((line, ""));
            Some((Pid(pid.parse().ok()?), args.to_owned()))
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
/// preferring `tty*` names (what `ps` prints) over aliases. Read on demand: only `tty`-printing callers
/// pay for the directory scan.
pub(super) fn tty_name(dev: TtyDev) -> Option<String> {
    let wanted = u64::try_from(dev.0).ok()?;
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
