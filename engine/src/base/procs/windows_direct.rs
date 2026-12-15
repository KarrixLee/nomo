//! The audited Windows process FFI (NOM-374, AV audit items 1 and 4): the kernel's process list from one Toolhelp
//! snapshot ([`list`]), one process read by its pid ([`read`]), one hard stop ([`terminate`]), our own token's
//! elevation ([`own_token_elevated`]), one child started inside its own job ([`spawn_in_job`]) and the network
//! adapters' IPv4 addresses for LAN ([`adapter_networks`], NOM-347). Every process
//! is opened with ONE access right, the least each question needs, and never with `PROCESS_VM_READ`: no read of
//! another process's memory anywhere.
//!
//! Why it exists: sysinfo answers a one-pid question with a Toolhelp snapshot of EVERY process (~1.7 ms on a CI
//! runner, ~7 ms on a PC with 460 processes), and splits a command line with shell32's `CommandLineToArgvW`,
//! which loads shell32, user32, gdi32 and combase into the process. A paired hook asked three such questions (its
//! parent, the helper check, the drainer check): about 12 ms of a 20 ms hook on a runner (NOM-348). Its
//! whole-table reads then opened every process, `lsass.exe` included, with `PROCESS_QUERY_INFORMATION |
//! PROCESS_VM_READ`, and its working-folder read copied the other process's parameters block with
//! `ReadProcessMemory`: to a behaviour engine an LSASS open with `VM_READ` is the classic credential-theft step
//! (Bitdefender's ATC deleted Nomo Desktop on the owner's test PC, 2026-12-12). sysinfo is now a test-only
//! reference. The job spawn (for the usage collector's sandbox) exists because joining a job after the start lets
//! a grandchild started in the first moments escape, so process-wrap started the child SUSPENDED, joined it, then
//! found its thread in a snapshot of every thread on the computer and resumed it: suspend, snapshot, resume is how
//! process hollowing starts, and a behaviour engine scores it so. Born inside a new kill-on-close job through
//! `PROC_THREAD_ATTRIBUTE_JOB_LIST` (Windows 10+), the child needs none of that; std cannot pass the attribute
//! (`raw_attribute` is unstable at 1.100).
//!
//! The THIRD audited `unsafe` in the engine (owner decision 2026-12-11; RUST-STYLE section 4;
//! `tests/supply_chain.rs` counts it). Twelve functions opt in, each with its own `#[expect(unsafe_code, ..)]`,
//! and each of their blocks holds one FFI call with its `SAFETY` argument (one test opts in too, to measure):
//! - [`read`]: `OpenProcess` (`PROCESS_QUERY_LIMITED_INFORMATION`), two `NtQueryInformationProcess`,
//!   `OpenProcessToken`, `GetTokenInformation(TokenUser)`, and the two `OwnedHandle::from_raw_handle`.
//! - [`created_of`]: `GetProcessTimes` on a handle [`read`] or [`terminate`] opened.
//! - [`image_of`]: `QueryFullProcessImageNameW` on [`read`]'s handle.
//! - [`list`]: `CreateToolhelp32Snapshot`, its `OwnedHandle::from_raw_handle`, `Process32FirstW`,
//!   `Process32NextW`; it opens no process.
//! - [`terminate`]: `OpenProcess` (`PROCESS_TERMINATE` and the limited right only), its
//!   `OwnedHandle::from_raw_handle`, `TerminateProcess` once the start read on that same handle matches.
//! - [`own_token_elevated`]: `GetTokenInformation(TokenElevation)` on our own token's pseudo-handle.
//! - [`spawn_in_job`]: two `InitializeProcThreadAttributeList` (size, then init), `UpdateProcThreadAttribute`,
//!   `CreateProcessW`, `DeleteProcThreadAttributeList`, and one `OwnedHandle::from_raw_handle` block for the
//!   child's process and thread.
//! - [`new_job`]: `CreateJobObjectW`, its `OwnedHandle::from_raw_handle`, `SetInformationJobObject`
//!   (kill-on-close).
//! - [`make_inheritable`]: `SetHandleInformation(HANDLE_FLAG_INHERIT)` on one of the child's three ends.
//! - [`wait_for_exit`]: `WaitForSingleObject`, `GetExitCodeProcess` on the child's handle.
//! - [`get_adapters_addresses`]: `LoadLibraryExW(iphlpapi.dll, LOAD_LIBRARY_SEARCH_SYSTEM32)`, `GetProcAddress`,
//!   and the `transmute` of that address to `GetAdaptersAddresses`' documented signature (the one type line,
//!   `GetAdaptersAddressesFn`, is counted too). Loaded in the helper
//!   only, never freed: a static import would be mapped at every hook start, and iphlpapi is no `KnownDLL`.
//! - [`adapter_networks`]: `GetAdaptersAddresses(AF_INET)` into an 8-byte-aligned word buffer, asked again with
//!   the size it names on `ERROR_BUFFER_OVERFLOW` (three tries, at most 1 MiB); [`walk_adapters`] decodes the
//!   linked list in safe code, following a pointer only when it lands inside that buffer.
//! - The test `hook_lookups_timing_iphlpapi_load`: `GetModuleHandleW`, `LoadLibraryExW`, `FreeLibrary`, to
//!   measure what a static import would cost.
//!
//! Every call writes only into locals whose exact sizes it passes, and every answer is decoded by safe code that
//! checks each offset and length against the bytes the kernel said it wrote. Every handle we open is an
//! `OwnedHandle` from the moment it exists (closed on every path, panics included). One handle is not, on
//! purpose: [`own_token_elevated`] reads our own token through `GetCurrentProcessToken()`'s pseudo-handle, which
//! is never opened or closed.
//!
//! Access: `PROCESS_QUERY_LIMITED_INFORMATION` is granted for most processes of other users and of higher
//! integrity too, so "it opened" never means "ours": the owner is the token's user SID, compared by the caller.
//! The command line comes from `NtQueryInformationProcess(ProcessCommandLineInformation)` (Windows 8.1+), which
//! copies the text for us: no read of the other process's memory, so no `PROCESS_VM_READ`. The program file comes
//! from `QueryFullProcessImageNameW`, which needs the same limited right.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::mem::{offset_of, size_of};
use std::net::Ipv4Addr;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::windows::io::{
    AsHandle as _, AsRawHandle as _, BorrowedHandle, FromRawHandle as _, OwnedHandle,
};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessBasicInformation, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    ERROR_BUFFER_OVERFLOW, ERROR_INVALID_PARAMETER, ERROR_SUCCESS, FARPROC, FILETIME, HANDLE,
    HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, NTSTATUS, STATUS_BUFFER_OVERFLOW,
    STATUS_BUFFER_TOO_SMALL, STATUS_INFO_LENGTH_MISMATCH, STATUS_PENDING, SetHandleInformation,
    UNICODE_STRING, WAIT_OBJECT_0,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_INFO, GAA_FLAG_SKIP_DNS_SERVER,
    GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST, IF_TYPE_SOFTWARE_LOOPBACK,
    IF_TYPE_TUNNEL, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_UNICAST_ADDRESS_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN, SOCKET_ADDRESS};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY,
    TOKEN_USER, TokenElevation, TokenUser,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, GetProcessTimes, INFINITE,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess, OpenProcessToken,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_BASIC_INFORMATION,
    PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

/// What one pid reads as.
#[derive(Debug)]
pub(super) enum Opened {
    /// No process has this pid.
    Gone,
    /// A process has it, but it refused even the least access right (a protected or System process), or the
    /// kernel would not answer for it: alive, with nothing known.
    Refused,
    /// The process, read.
    Read(Facts),
}

/// The facts [`read`] got for a process it opened.
#[derive(Debug)]
pub(super) struct Facts {
    /// The parent pid the kernel names, unchecked: Windows leaves a dead parent's pid on its children.
    pub(super) parent: u32,
    /// Its start, in 100 ns ticks since 1601 (a `FILETIME`); `None` when the kernel did not say.
    pub(super) created: Option<u64>,
    /// Its owner: the bytes of its token's user SID; `None` when the token cannot be opened (another user's).
    pub(super) owner: Option<Vec<u8>>,
    /// Its command line as the kernel keeps it, UTF-16, when it was asked for, the process has the owner given
    /// and the text could be read.
    pub(super) command: Option<Vec<u16>>,
    /// Its program file (`QueryFullProcessImageNameW`), on the same terms as `command`.
    pub(super) image: Option<PathBuf>,
}

/// What [`read`] copies out of a process besides its facts, and only out of one whose owner is `owner` (ours):
/// another user's text is never copied into this process.
#[derive(Debug, Clone, Copy)]
pub(super) struct Texts<'a> {
    /// The owner SID a process must have for any text to be read.
    pub(super) owner: &'a [u8],
    /// Its command line.
    pub(super) command: bool,
    /// Its program file.
    pub(super) image: bool,
}

/// One process as the kernel's process list names it ([`list`]).
#[derive(Debug)]
pub(super) struct Listed {
    pub(super) pid: u32,
    /// Its program's file name (`lsass.exe`), as the kernel keeps it.
    pub(super) exe: String,
}

/// The largest answer [`ProcessCommandLineInformation`] can give: a `UNICODE_STRING` and its text, whose length
/// is a `u16` count of bytes. A first try fits every ordinary command line; a longer one is asked again once at
/// the size the kernel names, never past this.
const COMMAND_MAX_BYTES: usize = size_of::<UNICODE_STRING>() + 65_536;
const COMMAND_FIRST_WORDS: usize = 512;

/// The longest Win32 path there is, in UTF-16 units, and its terminating NUL: every image name fits, one call.
const IMAGE_MAX_UNITS: usize = 32_768;

/// `TOKEN_USER` and the largest SID there is: every `TokenUser` answer fits, so one call, no retry.
const TOKEN_USER_WORDS: usize =
    (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<u64>());

/// Read `pid` directly (see the module notes), and the [`Texts`] asked for when it has their owner.
#[expect(unsafe_code, reason = "the audited one-pid read, NOM-374")]
pub(super) fn read(pid: u32, texts: Option<Texts<'_>>) -> Opened {
    // Every Windows pid is a multiple of 4, and the kernel ignores a pid's two low bits when it opens one, so
    // pid 4n + 1 would open 4n, and a refusal could not say which pid refused: no such pid, so gone.
    if !pid.is_multiple_of(4) {
        return Opened::Gone;
    }
    // SAFETY: `OpenProcess` takes three plain values and reads or writes no memory of ours. The handle it
    // returns, when not null, is owned by the `OwnedHandle` built from it next.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        let error = io::Error::last_os_error().raw_os_error();
        return if error == i32::try_from(ERROR_INVALID_PARAMETER).ok() {
            Opened::Gone
        } else {
            Opened::Refused
        };
    }
    // SAFETY: `raw` is a non-null process handle `OpenProcess` just opened for us and nothing else holds; the
    // `OwnedHandle` becomes its only owner and closes it exactly once (`CloseHandle`, all a process handle
    // needs) when it drops, on every path out of this function.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let handle: HANDLE = process.as_raw_handle();

    let mut basic = PROCESS_BASIC_INFORMATION::default();
    let basic_len = u32::try_from(size_of::<PROCESS_BASIC_INFORMATION>()).unwrap_or(0);
    // SAFETY: `handle` is open (owned by `process`, alive for this whole function). The kernel writes at most
    // `basic_len` bytes, the exact size of `basic`, a local of the right type for this class; the optional
    // return-length pointer is null, which the call allows.
    let status = unsafe {
        NtQueryInformationProcess(
            handle,
            ProcessBasicInformation,
            (&raw mut basic).cast(),
            basic_len,
            std::ptr::null_mut(),
        )
    };
    if status < 0 {
        return Opened::Refused;
    }
    // Only the pid asked for counts (see the low-bits note above). An exited process that a handle someone
    // holds keeps in existence is gone, from the moment a wait on it returns (a hard stop's "is it still
    // running?" depends on that). The process-table snapshot this read replaces drops it only once the kernel
    // has finished tearing it down, some milliseconds later (NOM-381).
    if usize::try_from(pid).ok() != Some(basic.UniqueProcessId)
        || basic.ExitStatus != STATUS_PENDING
    {
        return Opened::Gone;
    }

    let created = created_of(&process);

    let mut raw_token: HANDLE = std::ptr::null_mut();
    // SAFETY: `handle` is open; the kernel writes one handle value into `raw_token`, a local that outlives the
    // call. A token handle it writes is owned by the `OwnedHandle` built from it next.
    let token_opened = unsafe { OpenProcessToken(handle, TOKEN_QUERY, &raw mut raw_token) } != 0;
    let owner = (token_opened && !raw_token.is_null())
        .then(|| {
            // SAFETY: `raw_token` is a non-null token handle `OpenProcessToken` just opened for us and nothing
            // else holds; the `OwnedHandle` is its only owner and closes it once, when this closure returns.
            let token = unsafe { OwnedHandle::from_raw_handle(raw_token) };
            let mut buf = [0u64; TOKEN_USER_WORDS];
            let buf_len = u32::try_from(size_of_val(&buf)).unwrap_or(0);
            let mut written = 0u32;
            // SAFETY: `token` is open; the kernel writes at most `buf_len` bytes, the exact size of `buf` (8-byte
            // aligned, as `TOKEN_USER` needs), and the answer's length into `written`, both locals alive until
            // the call returns.
            let ok = unsafe {
                GetTokenInformation(
                    token.as_raw_handle(),
                    TokenUser,
                    buf.as_mut_ptr().cast(),
                    buf_len,
                    &raw mut written,
                )
            } != 0;
            if ok { user_sid(&buf, written) } else { None }
        })
        .flatten();

    let ours = texts.filter(|t| owner.as_deref() == Some(t.owner));
    let command = ours.filter(|t| t.command).and_then(|_| {
        let mut buf = vec![0u64; COMMAND_FIRST_WORDS];
        for _ in 0..2 {
            let buf_len = u32::try_from(size_of_val(buf.as_slice())).ok()?;
            let mut needed = 0u32;
            // SAFETY: `handle` is open; the kernel writes at most `buf_len` bytes, the exact size of `buf`'s
            // initialised, exclusively borrowed contents (8-byte aligned, as the `UNICODE_STRING` at its
            // start needs), and the size it needs into `needed`, a local alive until the call returns.
            let status = unsafe {
                NtQueryInformationProcess(
                    handle,
                    ProcessCommandLineInformation,
                    buf.as_mut_ptr().cast(),
                    buf_len,
                    &raw mut needed,
                )
            };
            if status >= 0 {
                return unicode_string(&buf, needed);
            }
            buf = larger_buffer(status, needed, buf.len())?;
        }
        None
    });
    let image = ours.filter(|t| t.image).and_then(|_| image_of(&process));

    Opened::Read(Facts {
        parent: u32::try_from(basic.InheritedFromUniqueProcessId).unwrap_or(0),
        created,
        owner,
        command,
        image,
    })
}

/// `GetCurrentProcessToken()`: this process's own token as a pseudo-handle (-4), with `TOKEN_QUERY` access, valid
/// for the whole life of the process and never closed (Windows 8+). The SDK defines it as an inline function, so
/// windows-sys has no symbol for it; the value is the one `processthreadsapi.h` returns.
const CURRENT_PROCESS_TOKEN: HANDLE = std::ptr::without_provenance_mut(usize::MAX - 3);

/// Is this process's own token elevated (`TokenElevation`: an administrator's full token, or SYSTEM's)? `None`
/// when the kernel did not answer. It opens nothing: no other process, no registry key (the AV audit of
/// 2026-12-12: a write-access open of `HKLM\SOFTWARE`, the probe this replaces, is what behaviour engines score).
#[expect(unsafe_code, reason = "the audited own-token elevation read")]
pub(crate) fn own_token_elevated() -> Option<bool> {
    let mut elevation = TOKEN_ELEVATION::default();
    let len = u32::try_from(size_of::<TOKEN_ELEVATION>()).ok()?;
    let mut written = 0u32;
    // SAFETY: `CURRENT_PROCESS_TOKEN` is the pseudo-handle of our own token, valid for the life of the process
    // and never closed. The kernel writes at most `len` bytes, the exact size of `elevation`, a local of the type
    // this class answers with, and the answer's length into `written`; both live until the call returns.
    let ok = unsafe {
        GetTokenInformation(
            CURRENT_PROCESS_TOKEN,
            TokenElevation,
            (&raw mut elevation).cast(),
            len,
            &raw mut written,
        )
    } != 0;
    (ok && written == len).then_some(elevation.TokenIsElevated != 0)
}

/// When an open process started, in 100 ns ticks since 1601 (a `FILETIME`); `None` when the kernel did not say.
#[expect(unsafe_code, reason = "the audited start-time read, NOM-374")]
fn created_of(process: &OwnedHandle) -> Option<u64> {
    let (mut created, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: `process` is open (borrowed for the whole call); the four pointers are distinct `FILETIME`
    // locals, each written once by the kernel and alive until the call returns.
    let timed = unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &raw mut created,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    } != 0;
    timed.then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// The program file of an open process (`QueryFullProcessImageNameW`, the limited access right is enough).
#[expect(unsafe_code, reason = "the audited program file read, AV audit item 1")]
fn image_of(process: &OwnedHandle) -> Option<PathBuf> {
    let mut buf = vec![0u16; IMAGE_MAX_UNITS];
    let mut len = u32::try_from(buf.len()).ok()?;
    // SAFETY: `process` is open (borrowed for the whole call); the kernel writes at most `len` UTF-16 units, the
    // exact length of `buf`'s initialised, exclusively borrowed contents, and the count it wrote (without the
    // NUL) back into `len`, a local alive until the call returns.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_WIN32,
            buf.as_mut_ptr(),
            &raw mut len,
        )
    } != 0;
    let text = buf.get(..usize::try_from(len).ok()?).filter(|_| ok)?;
    Some(PathBuf::from(OsString::from_wide(text)))
}

/// Every process the kernel lists, from ONE Toolhelp snapshot: pid and program file name. The snapshot
/// is a copy of the kernel's list, so no process is opened. Empty when the snapshot fails.
#[expect(unsafe_code, reason = "the audited process list, AV audit item 1")]
pub(super) fn list() -> Vec<Listed> {
    // SAFETY: `CreateToolhelp32Snapshot` takes two plain values and reads or writes no memory of ours. The
    // handle it returns, when valid, is owned by the `OwnedHandle` built from it next.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE || raw.is_null() {
        return Vec::new();
    }
    // SAFETY: `raw` is a valid snapshot handle `CreateToolhelp32Snapshot` just opened for us and nothing else
    // holds; the `OwnedHandle` becomes its only owner and closes it exactly once (`CloseHandle`, all a snapshot
    // needs) when it drops, on every path out of this function.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = PROCESSENTRY32W {
        dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0),
        ..PROCESSENTRY32W::default()
    };
    let mut out = Vec::new();
    // SAFETY: `snapshot` is open; the kernel writes one `PROCESSENTRY32W` into `entry`, a local whose `dwSize`
    // names its exact size, alive until the call returns.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &raw mut entry) } != 0;
    while more {
        out.push(listed(&entry));
        // SAFETY: as for `Process32FirstW` above: `snapshot` is open and `entry` is the same sized local.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &raw mut entry) } != 0;
    }
    out
}

/// A list entry's facts; the name ends at its first NUL (or fills the field).
fn listed(entry: &PROCESSENTRY32W) -> Listed {
    let name = entry.szExeFile.split(|u| *u == 0).next().unwrap_or(&[]);
    Listed {
        pid: entry.th32ProcessID,
        exe: String::from_utf16_lossy(name),
    }
}

/// The hard stop of `pid`, only when `is_it` accepts its start ([`Facts::created`]) read on the SAME handle the
/// stop goes through, so a pid reused between the check and the stop is never hit: `TerminateProcess` with exit
/// code 1 (what `taskkill /F` gave) on a handle opened with `PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION`
/// and nothing more. True when it was carried out; an exited process (one a handle still keeps) fails it with
/// "access denied", so false.
#[expect(unsafe_code, reason = "the audited hard stop, AV audit item 1")]
pub(super) fn terminate(pid: u32, is_it: impl FnOnce(Option<u64>) -> bool) -> bool {
    // As in `read`: the kernel ignores a pid's two low bits, so 4n + 1 would stop process 4n.
    if !pid.is_multiple_of(4) {
        return false;
    }
    // SAFETY: `OpenProcess` takes three plain values and reads or writes no memory of ours. The handle it
    // returns, when not null, is owned by the `OwnedHandle` built from it next.
    let raw = unsafe {
        OpenProcess(
            PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
    if raw.is_null() {
        return false;
    }
    // SAFETY: `raw` is a non-null process handle `OpenProcess` just opened for us and nothing else holds; the
    // `OwnedHandle` becomes its only owner and closes it exactly once when it drops.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    if !is_it(created_of(&process)) {
        return false;
    }
    // SAFETY: `process` is open with `PROCESS_TERMINATE`; the call takes it and a plain exit code and touches
    // no memory of ours.
    unsafe { TerminateProcess(process.as_raw_handle(), 1) != 0 }
}

/// The buffer to ask [`ProcessCommandLineInformation`] again with, when `status` says `words` were too few and
/// `needed` bytes (never past [`COMMAND_MAX_BYTES`]) are more; `None` for any other answer.
fn larger_buffer(status: NTSTATUS, needed: u32, words: usize) -> Option<Vec<u64>> {
    let short = [
        STATUS_INFO_LENGTH_MISMATCH,
        STATUS_BUFFER_TOO_SMALL,
        STATUS_BUFFER_OVERFLOW,
    ]
    .contains(&status);
    let bytes = usize::try_from(needed).ok()?;
    let needed = bytes.div_ceil(size_of::<u64>());
    (short && needed > words && bytes <= COMMAND_MAX_BYTES).then(|| vec![0u64; needed])
}

/// The bytes the kernel wrote into a word buffer: at most `written`, never past the buffer.
fn written_bytes(buf: &[u64], written: u32) -> Vec<u8> {
    let written = usize::try_from(written).unwrap_or(usize::MAX);
    buf.iter()
        .flat_map(|w| w.to_ne_bytes())
        .take(written)
        .collect()
}

/// A pointer-sized field at `offset` of an answer in `bytes`.
fn pointer_at(bytes: &[u8], offset: usize) -> Option<usize> {
    let field = bytes.get(offset..offset.checked_add(size_of::<usize>())?)?;
    Some(usize::from_ne_bytes(field.try_into().ok()?))
}

/// Where a pointer the kernel wrote into an answer points inside that answer: its offset from `base`, the
/// address of the buffer the answer lies in, with `len` bytes there; `None` when it points anywhere else.
fn inside(bytes: &[u8], base: usize, pointer: usize, len: usize) -> Option<&[u8]> {
    let start = pointer.checked_sub(base)?;
    bytes.get(start..start.checked_add(len)?)
}

/// The user SID in a `TOKEN_USER` answer: its `Sid` points just past the struct, into the same buffer. A SID is
/// 8 bytes of header (revision, sub-authority count, 6-byte authority) and 4 bytes per sub-authority.
fn user_sid(buf: &[u64], written: u32) -> Option<Vec<u8>> {
    let bytes = written_bytes(buf, written);
    let sid_field = offset_of!(TOKEN_USER, User) + offset_of!(SID_AND_ATTRIBUTES, Sid);
    let sid = pointer_at(&bytes, sid_field)?;
    let base = buf.as_ptr() as usize;
    let count = *inside(&bytes, base, sid, 8)?.get(1)?;
    let sid = inside(&bytes, base, sid, 8 + 4 * usize::from(count))?;
    Some(sid.to_vec())
}

/// The text of a `UNICODE_STRING` answer: `Length` bytes at `Buffer`, which points just past the struct, into
/// the same buffer.
fn unicode_string(buf: &[u64], written: u32) -> Option<Vec<u16>> {
    let bytes = written_bytes(buf, written);
    let len_field = offset_of!(UNICODE_STRING, Length);
    let len = u16::from_ne_bytes(bytes.get(len_field..len_field + 2)?.try_into().ok()?);
    let text = pointer_at(&bytes, offset_of!(UNICODE_STRING, Buffer))?;
    let text = inside(&bytes, buf.as_ptr() as usize, text, usize::from(len))?;
    Some(
        text.as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_ne_bytes(*pair))
            .collect(),
    )
}

/// What [`spawn_in_job`] started: the child, born inside its own job, and the reading ends of its output.
#[derive(Debug)]
pub(crate) struct JobChild {
    /// The child's process handle, to wait on ([`wait_for_exit`]).
    pub(crate) process: OwnedHandle,
    /// The job: kill-on-close, and this is its only handle (the child never gets one), so dropping it ends
    /// every process in the job, the child and all it started.
    pub(crate) job: OwnedHandle,
    pub(crate) stdout: io::PipeReader,
    pub(crate) stderr: io::PipeReader,
}

/// The attributes [`spawn_in_job`] hands `CreateProcessW`: the job and the handle list.
const ATTRIBUTES: u32 = 2;

/// Start `program` with `args` as a child born inside a new kill-on-close job (`PROC_THREAD_ATTRIBUTE_JOB_LIST`,
/// Windows 10+), so it is never started suspended and no thread is looked up to resume it: everything it ever
/// starts is in the job from its first instruction. Exactly `vars` as its environment, `cwd` as its working
/// folder, `flags` as its creation flags, stdin the null device, stdout and stderr pipes whose reading ends come
/// back, and a handle list naming only those three, so no other inheritable handle of ours reaches it.
///
/// # Errors
///
/// A NUL inside the program, an argument or a variable (`InvalidInput`), or the OS error of the step that
/// failed; nothing is left running.
#[expect(unsafe_code, reason = "the audited job spawn, AV audit item 4")]
pub(crate) fn spawn_in_job(
    program: &Path,
    args: &[&str],
    vars: &[(String, OsString)],
    cwd: &Path,
    flags: u32,
) -> io::Result<JobChild> {
    let application = wide_nul(program.as_os_str())?;
    let mut line = command_line(program.as_os_str(), args)?;
    let environment = environment_block(vars)?;
    let directory = wide_nul(cwd.as_os_str())?;

    let job = new_job()?;

    let (stdout, child_stdout) = io::pipe()?;
    let (stderr, child_stderr) = io::pipe()?;
    let child_stdin = std::fs::File::open(r"\\.\NUL")?;
    // The three handles the child gets, in STARTUPINFO's order. The handle list below requires them inheritable.
    // ponytail: from here to the `drop` after `CreateProcessW` returns, which spans the whole call
    // (milliseconds, longer while an antivirus scans the new image), a std spawn on another thread (no handle
    // list) would inherit them too, and that child would hold our pipes until it exits: the read then ends
    // after DRAIN_GRACE with `Note::PipesHeld`. std's own spawn lock is private; at Rust 1.101
    // `Command::inherit_handles(false)` (NOM-361) closes this for every std spawn of ours.
    let ends = [
        child_stdin.as_handle(),
        child_stdout.as_handle(),
        child_stderr.as_handle(),
    ];
    for end in ends {
        make_inheritable(end)?;
    }
    let inherited: [HANDLE; 3] = ends.map(|end| end.as_raw_handle());

    let mut list_len = 0usize;
    // SAFETY: the size query: a null list, as the call documents for it, and `list_len`, a local, receives the
    // size. It "fails" with ERROR_INSUFFICIENT_BUFFER by design, so its answer is the size alone.
    let _ = unsafe {
        InitializeProcThreadAttributeList(std::ptr::null_mut(), ATTRIBUTES, 0, &raw mut list_len)
    };
    let mut list_buf = vec![0usize; list_len.div_ceil(size_of::<usize>())];
    let list: LPPROC_THREAD_ATTRIBUTE_LIST = list_buf.as_mut_ptr().cast();
    // SAFETY: `list` points at `list_buf`, at least `list_len` bytes (pointer-aligned), which the kernel
    // initialises for `ATTRIBUTES` attributes; `list_buf` lives, unmoved, until after the delete below.
    if unsafe { InitializeProcThreadAttributeList(list, ATTRIBUTES, 0, &raw mut list_len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let job_value: HANDLE = job.as_raw_handle();
    let attributes: [(u32, *const std::ffi::c_void, usize); 2] = [
        (
            PROC_THREAD_ATTRIBUTE_JOB_LIST,
            (&raw const job_value).cast(),
            size_of::<HANDLE>(),
        ),
        (
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            inherited.as_ptr().cast(),
            size_of_val(&inherited),
        ),
    ];
    let mut created = Ok(());
    for (attribute, value, len) in attributes {
        // SAFETY: `list` was initialised above for `ATTRIBUTES` attributes and this adds each one once. The
        // list keeps the POINTER `value`, which points at `len` bytes of `job_value` or `inherited`, locals that
        // outlive `CreateProcessW` below; the optional out-pointers are null, as the call allows.
        let updated = unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                usize::try_from(attribute).unwrap_or(usize::MAX),
                value,
                len,
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if updated == 0 {
            created = Err(io::Error::last_os_error());
            break;
        }
    }
    let mut info = PROCESS_INFORMATION::default();
    if created.is_ok() {
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: u32::try_from(size_of::<STARTUPINFOEXW>()).unwrap_or(0),
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: child_stdin.as_raw_handle(),
                hStdOutput: child_stdout.as_raw_handle(),
                hStdError: child_stderr.as_raw_handle(),
                ..STARTUPINFOW::default()
            },
            lpAttributeList: list,
        };
        // SAFETY: every pointer is to a local alive until the call returns: `application`, `directory` and
        // `environment` NUL-terminated (the block double-NUL-terminated, UTF-16 as CREATE_UNICODE_ENVIRONMENT
        // says), `line` NUL-terminated and writable (the call may modify it), `startup` an initialised
        // STARTUPINFOEXW whose `cb` is its size (EXTENDED_STARTUPINFO_PRESENT says so) and whose list is set up
        // above, `info` written once. The handles in `startup` are open locals. Null security attributes.
        let ok = unsafe {
            CreateProcessW(
                application.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                flags | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                directory.as_ptr(),
                (&raw const startup).cast(),
                &raw mut info,
            )
        };
        if ok == 0 {
            created = Err(io::Error::last_os_error());
        }
    }
    // SAFETY: `list` was initialised above (an early return covers the failed init) and is deleted once, here,
    // after its last use; `list_buf` still holds its memory.
    unsafe { DeleteProcThreadAttributeList(list) };
    created?;
    // Our copies of the child's ends close now: the pipes end when the child's tree is done with them.
    drop((child_stdin, child_stdout, child_stderr));
    // SAFETY: `CreateProcessW` succeeded, so both are fresh, non-null handles opened for us that nothing else
    // holds; each `OwnedHandle` is its only owner and closes it once (the thread's on return: unused).
    let [process, _thread] =
        [info.hProcess, info.hThread].map(|raw| unsafe { OwnedHandle::from_raw_handle(raw) });
    Ok(JobChild {
        process,
        job,
        stdout,
        stderr,
    })
}

/// A new job whose only limit is kill-on-close: the processes in it end when its last handle closes. The
/// handle returned is that last handle (nothing else gets one).
#[expect(unsafe_code, reason = "the audited job spawn's job, AV audit item 4")]
fn new_job() -> io::Result<OwnedHandle> {
    // SAFETY: `CreateJobObjectW` with null attributes and a null name reads no memory of ours. The handle it
    // returns, when not null, is owned by the `OwnedHandle` built from it next.
    let raw_job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw_job.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw_job` is a non-null job handle `CreateJobObjectW` just created for us and nothing else holds;
    // the `OwnedHandle` is its only owner and closes it once, on every path.
    let job = unsafe { OwnedHandle::from_raw_handle(raw_job) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let limits_len = u32::try_from(size_of_val(&limits)).map_err(io::Error::other)?;
    // SAFETY: `job` is open; the kernel reads exactly `limits_len` bytes, the size of `limits`, a local of the
    // type this class takes, alive until the call returns.
    let limited = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            limits_len,
        )
    };
    if limited == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

/// Mark `handle` inheritable: only a handle the list in [`spawn_in_job`] names reaches the child.
///
/// # Errors
///
/// The OS error of a refused call.
#[expect(unsafe_code, reason = "the audited spawn's handles, AV audit item 4")]
fn make_inheritable(handle: BorrowedHandle<'_>) -> io::Result<()> {
    // SAFETY: `SetHandleInformation` takes a handle value and two flag words and touches no memory of ours;
    // `handle` is borrowed, so open for the call. Only the inherit flag is set.
    if unsafe {
        SetHandleInformation(
            handle.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Block until `process` exits, then its exit code. Run on tokio's blocking pool: a kernel wait, no timer.
///
/// # Errors
///
/// The OS error of a failed wait or read (a handle without the rights, which `CreateProcessW`'s never lacks).
#[expect(unsafe_code, reason = "the audited job spawn's wait, AV audit item 4")]
pub(crate) fn wait_for_exit(process: &OwnedHandle) -> io::Result<u32> {
    // SAFETY: `process` is open for the whole borrow; the wait takes a handle value and a timeout and touches
    // no memory of ours.
    if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut code = 0u32;
    // SAFETY: `process` is open; the kernel writes one u32 into `code`, a local alive until the call returns.
    if unsafe { GetExitCodeProcess(process.as_raw_handle(), &raw mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(code)
}

const QUOTE: u16 = b'"' as u16;
const BACKSLASH: u16 = b'\\' as u16;

/// `text` as UTF-16 with a closing NUL; a NUL inside would cut it short, so it is refused.
fn wide_nul(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = text.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    wide.push(0);
    Ok(wide)
}

/// The command line std builds for `Command::new(program).args(args)`, NUL-terminated: the program always in
/// quotes (a file name cannot hold `"`, so one that does is refused), each argument quoted when it is empty or
/// holds a space or tab, and a `"` escaped with a backslash, the backslashes before it (and before a closing
/// quote) doubled, as the C runtime's split undoes it.
fn command_line(program: &OsStr, args: &[&str]) -> io::Result<Vec<u16>> {
    let mut line = vec![QUOTE];
    line.extend(program.encode_wide());
    if line.iter().skip(1).any(|u| *u == QUOTE) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    line.push(QUOTE);
    for arg in args {
        line.push(u16::from(b' '));
        let quote = arg.is_empty() || arg.contains([' ', '\t']);
        if quote {
            line.push(QUOTE);
        }
        let mut backslashes = 0;
        for unit in arg.encode_utf16() {
            if unit == BACKSLASH {
                backslashes += 1;
            } else {
                if unit == QUOTE {
                    line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
                }
                backslashes = 0;
            }
            line.push(unit);
        }
        if quote {
            line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
            line.push(QUOTE);
        }
    }
    if line.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    line.push(0);
    Ok(line)
}

/// `vars` as the block `CreateProcessW` takes with `CREATE_UNICODE_ENVIRONMENT`: `NAME=value`, each NUL-terminated,
/// sorted by name ignoring case (ASCII: every name we pass is), a later name replacing an earlier one in any case
/// (Windows names are case-blind), then a closing NUL. A name that is empty or holds `=`, or a NUL anywhere, is
/// refused.
fn environment_block(vars: &[(String, OsString)]) -> io::Result<Vec<u16>> {
    let mut sorted = BTreeMap::new();
    for (name, value) in vars {
        if name.is_empty() || name.contains(['=', '\0']) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        sorted.insert(name.to_ascii_uppercase(), (name, value));
    }
    let mut block = Vec::new();
    for (name, value) in sorted.into_values() {
        block.extend(name.encode_utf16());
        block.push(u16::from(b'='));
        let start = block.len();
        block.extend(value.encode_wide());
        if block.iter().skip(start).any(|u| *u == 0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        block.push(0);
    }
    // An empty block is two NULs.
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// `GetAdaptersAddresses`, as iphlpapi.dll exports it.
type GetAdaptersAddressesFn = unsafe extern "system" fn(
    u32,
    u32,
    *const core::ffi::c_void,
    *mut IP_ADAPTER_ADDRESSES_LH,
    *mut u32,
) -> u32;

/// The first buffer for [`adapter_networks`]: the 15 KB Microsoft suggests, which fits a typical PC's adapters.
const ADAPTERS_FIRST_WORDS: usize = 15 * 1024 / size_of::<u64>();
/// No adapter list is larger than this; a larger ask reads as no adapters.
const ADAPTERS_MAX_BYTES: usize = 1 << 20;
/// Asks before giving up: an adapter appearing between the size answer and the next ask asks for more again.
const ADAPTERS_TRIES: usize = 3;
/// Walk limits, so a list that loops (never seen) still ends.
const MAX_ADAPTERS: usize = 256;
const MAX_ADDRESSES: usize = 64;

/// iphlpapi.dll's `GetAdaptersAddresses`, loaded once, in the helper only, the first time the LAN asks. Not a
/// static import: every hook starts nomo.exe and the loader maps each statically imported DLL at start, and
/// iphlpapi is no `KnownDLL` (NOM-347). From System32 only (`LOAD_LIBRARY_SEARCH_SYSTEM32`), never beside the exe.
/// Never unloaded: the helper asks again every 5 s while paired. `None` when it cannot be loaded.
#[expect(unsafe_code, reason = "the audited adapter list's loader, NOM-347")]
fn get_adapters_addresses() -> Option<GetAdaptersAddressesFn> {
    static LOADED: OnceLock<Option<GetAdaptersAddressesFn>> = OnceLock::new();
    *LOADED.get_or_init(|| {
        let name: Vec<u16> = "iphlpapi.dll\0".encode_utf16().collect();
        // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call; the file handle argument is
        // null as the call requires; the flag only restricts where the DLL is looked for. The module it returns,
        // when not null, stays loaded for the life of the process (never freed, so the function pointer taken
        // from it below stays valid).
        let module = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is the loaded module just returned (never freed); the name is a NUL-terminated ASCII
        // C string literal.
        let found: FARPROC =
            unsafe { GetProcAddress(module, c"GetAdaptersAddresses".as_ptr().cast()) };
        // SAFETY: `GetAdaptersAddresses` is documented (iphlpapi.h) with exactly this signature and the
        // `system` (stdcall/win64) convention; windows-sys declares it the same way. An optional function
        // pointer to another optional function pointer of the same size, `None` staying `None`.
        unsafe { std::mem::transmute::<FARPROC, Option<GetAdaptersAddressesFn>>(found) }
    })
}

/// This computer's IPv4 addresses with their prefix lengths, from the adapters that are up and have a hardware
/// address, skipping the loopback pseudo-interface and tunnels (`IfType`): layer-3 tunnels (wintun: fake-IP
/// proxies, most VPNs) have no MAC. Not sorted. Nothing on any failure. Called at most once per 5 s
/// (`lan::hint::with_interface_networks`).
#[expect(unsafe_code, reason = "the audited adapter list, NOM-347")]
pub(crate) fn adapter_networks() -> Vec<(Ipv4Addr, u8)> {
    let Some(get) = get_adapters_addresses() else {
        return Vec::new();
    };
    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_SKIP_DNS_INFO
        | GAA_FLAG_SKIP_FRIENDLY_NAME;
    let mut words = ADAPTERS_FIRST_WORDS;
    for _ in 0..ADAPTERS_TRIES {
        // Words, so the buffer is aligned for the structures the call lays out in it.
        let mut buf = vec![0u64; words];
        let Ok(mut len) = u32::try_from(words * size_of::<u64>()) else {
            return Vec::new();
        };
        // SAFETY: `get` is `GetAdaptersAddresses` (see the loader). The call writes at most `len` bytes into
        // `buf`, which holds exactly that many, 8-byte aligned, and writes the size it needs into `len` (a local)
        // when they are too few; the reserved argument is null as documented. Everything it writes is decoded by
        // [`walk_adapters`], which reads only bytes inside `buf`.
        let status = unsafe {
            get(
                u32::from(AF_INET),
                flags,
                std::ptr::null(),
                buf.as_mut_ptr().cast(),
                &raw mut len,
            )
        };
        match status {
            ERROR_SUCCESS => return walk_adapters(&buf),
            ERROR_BUFFER_OVERFLOW => {
                let needed = usize::try_from(len).unwrap_or(usize::MAX);
                if needed > ADAPTERS_MAX_BYTES {
                    return Vec::new();
                }
                words = needed.div_ceil(size_of::<u64>()).max(words + 1);
            }
            _ => return Vec::new(),
        }
    }
    Vec::new()
}

/// Decode a `GetAdaptersAddresses` answer laid out in `buf`: the adapter list starts at `buf`'s first byte, and
/// every pointer in it points into `buf`. Safe code only: a pointer anywhere else, or a structure that would
/// run past the end, ends that chain.
fn walk_adapters(buf: &[u64]) -> Vec<(Ipv4Addr, u8)> {
    let bytes = written_bytes(buf, u32::MAX);
    let base = buf.as_ptr() as usize;
    let u32_at = |b: &[u8], offset: usize| -> Option<u32> {
        Some(u32::from_ne_bytes(
            b.get(offset..offset + 4)?.try_into().ok()?,
        ))
    };
    let mut out = Vec::new();
    let mut next = base;
    for _ in 0..MAX_ADAPTERS {
        let Some(adapter) = inside(&bytes, base, next, size_of::<IP_ADAPTER_ADDRESSES_LH>()) else {
            break;
        };
        let if_type = u32_at(adapter, offset_of!(IP_ADAPTER_ADDRESSES_LH, IfType));
        let up = u32_at(adapter, offset_of!(IP_ADAPTER_ADDRESSES_LH, OperStatus))
            .and_then(|s| i32::try_from(s).ok())
            == Some(IfOperStatusUp);
        let has_mac = u32_at(
            adapter,
            offset_of!(IP_ADAPTER_ADDRESSES_LH, PhysicalAddressLength),
        )
        .is_some_and(|n| n > 0);
        if up && has_mac && !matches!(if_type, Some(IF_TYPE_SOFTWARE_LOOPBACK | IF_TYPE_TUNNEL)) {
            let first = pointer_at(
                adapter,
                offset_of!(IP_ADAPTER_ADDRESSES_LH, FirstUnicastAddress),
            );
            out.extend(unicast_ipv4(&bytes, base, first.unwrap_or(0)));
        }
        match pointer_at(adapter, offset_of!(IP_ADAPTER_ADDRESSES_LH, Next)) {
            Some(n) if n != 0 => next = n,
            _ => break,
        }
    }
    out
}

/// The IPv4 addresses of one adapter's unicast chain, starting at `first`, with their on-link prefix lengths.
fn unicast_ipv4(bytes: &[u8], base: usize, first: usize) -> Vec<(Ipv4Addr, u8)> {
    let mut out = Vec::new();
    let mut next = first;
    for _ in 0..MAX_ADDRESSES {
        if next == 0 {
            break;
        }
        let Some(entry) = inside(
            bytes,
            base,
            next,
            size_of::<IP_ADAPTER_UNICAST_ADDRESS_LH>(),
        ) else {
            break;
        };
        let prefix = entry
            .get(offset_of!(
                IP_ADAPTER_UNICAST_ADDRESS_LH,
                OnLinkPrefixLength
            ))
            .copied();
        let sockaddr = pointer_at(
            entry,
            offset_of!(IP_ADAPTER_UNICAST_ADDRESS_LH, Address)
                + offset_of!(SOCKET_ADDRESS, lpSockaddr),
        );
        // The socket address must say it is at least a `SOCKADDR_IN` long before one is read there.
        let length_field = offset_of!(IP_ADAPTER_UNICAST_ADDRESS_LH, Address)
            + offset_of!(SOCKET_ADDRESS, iSockaddrLength);
        let long_enough = entry
            .get(length_field..length_field + 4)
            .and_then(|b| b.try_into().ok())
            .map(i32::from_ne_bytes)
            .and_then(|n| usize::try_from(n).ok())
            .is_some_and(|n| n >= size_of::<SOCKADDR_IN>());
        let address = sockaddr
            .filter(|_| long_enough)
            .and_then(|at| inside(bytes, base, at, size_of::<SOCKADDR_IN>()))
            .and_then(|sa| {
                let family = sa.get(offset_of!(SOCKADDR_IN, sin_family)..)?.get(..2)?;
                let ip: [u8; 4] = sa
                    .get(offset_of!(SOCKADDR_IN, sin_addr)..)?
                    .get(..4)?
                    .try_into()
                    .ok()?;
                (u16::from_ne_bytes(family.try_into().ok()?) == AF_INET)
                    .then_some(Ipv4Addr::from(ip))
            });
        if let (Some(ip), Some(prefix)) = (address, prefix) {
            out.push((ip, prefix));
        }
        next = pointer_at(entry, offset_of!(IP_ADAPTER_UNICAST_ADDRESS_LH, Next)).unwrap_or(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::STATUS_ACCESS_DENIED;

    /// A `UNICODE_STRING` answer laid out in a word buffer as the kernel lays it out: the struct, then its text.
    fn answer(text: &str) -> (Vec<u64>, u32) {
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut buf = vec![0u64; 2 + units.len().div_ceil(4)];
        let base = buf.as_ptr() as usize;
        let mut bytes = written_bytes(&buf, u32::MAX);
        let len = u16::try_from(units.len() * 2).unwrap();
        bytes[..2].copy_from_slice(&len.to_ne_bytes());
        let text_at = size_of::<UNICODE_STRING>();
        bytes[offset_of!(UNICODE_STRING, Buffer)..][..size_of::<usize>()]
            .copy_from_slice(&(base + text_at).to_ne_bytes());
        for (i, u) in units.iter().enumerate() {
            bytes[text_at + 2 * i..][..2].copy_from_slice(&u.to_ne_bytes());
        }
        for (word, chunk) in buf.iter_mut().zip(bytes.as_chunks::<8>().0) {
            *word = u64::from_ne_bytes(*chunk);
        }
        let written = u32::try_from(text_at + units.len() * 2).unwrap();
        (buf, written)
    }

    #[test]
    fn a_unicode_string_answer_decodes_only_inside_its_bytes() {
        let (buf, written) = answer(r#""C:\nomo\nomo.exe" cc-watchdog"#);
        let text = unicode_string(&buf, written).unwrap();
        assert_eq!(
            String::from_utf16(&text).unwrap(),
            r#""C:\nomo\nomo.exe" cc-watchdog"#
        );
        // Fewer bytes written than the length claims: refused, never read past what the kernel wrote.
        assert_eq!(unicode_string(&buf, written - 2), None);
        assert_eq!(unicode_string(&buf, 3), None);
        // A text pointer past the buffer: refused.
        let mut buf = buf;
        buf[1] = buf[1].wrapping_add(4096);
        assert_eq!(unicode_string(&buf, written), None);
    }

    #[test]
    fn a_unicode_string_answer_with_a_bad_pointer_or_length_is_refused() {
        let (mut buf, written) = answer("exe a");
        // A text pointer below the buffer: refused, no wrap-around.
        let at = buf[1];
        buf[1] = at.wrapping_sub(64);
        assert_eq!(unicode_string(&buf, written), None);
        buf[1] = 0;
        assert_eq!(unicode_string(&buf, written), None);
        // An odd byte length: the trailing half unit is dropped, never read as a whole one.
        buf[1] = at;
        buf[0] = (buf[0] & !0xFFFF) | 9;
        assert_eq!(
            unicode_string(&buf, written).map(|t| String::from_utf16(&t).unwrap()),
            Some("exe ".to_owned())
        );
    }

    #[test]
    fn a_larger_buffer_only_for_a_short_answer_within_the_cap() {
        let max = u32::try_from(COMMAND_MAX_BYTES).unwrap();
        let grown =
            larger_buffer(STATUS_INFO_LENGTH_MISMATCH, 10_000, COMMAND_FIRST_WORDS).unwrap();
        assert_eq!(grown.len(), 1_250);
        assert!(larger_buffer(STATUS_BUFFER_TOO_SMALL, max, COMMAND_FIRST_WORDS).is_some());
        assert!(larger_buffer(STATUS_BUFFER_OVERFLOW, max, COMMAND_FIRST_WORDS).is_some());
        assert_eq!(
            larger_buffer(STATUS_INFO_LENGTH_MISMATCH, max + 1, COMMAND_FIRST_WORDS),
            None,
            "over the cap"
        );
        assert_eq!(
            larger_buffer(STATUS_INFO_LENGTH_MISMATCH, u32::MAX, COMMAND_FIRST_WORDS),
            None
        );
        assert_eq!(
            larger_buffer(STATUS_INFO_LENGTH_MISMATCH, 4_096, COMMAND_FIRST_WORDS),
            None,
            "fits already"
        );
        assert_eq!(
            larger_buffer(STATUS_INFO_LENGTH_MISMATCH, 100, COMMAND_FIRST_WORDS),
            None
        );
        // Not "too small", so no second try whatever size it names.
        assert_eq!(
            larger_buffer(STATUS_ACCESS_DENIED, 10_000, COMMAND_FIRST_WORDS),
            None
        );
    }

    /// The token read says what the registry probe it replaced said on this machine (an elevated administrator
    /// may open `HKLM\SOFTWARE` for writing, nobody else may): the same answer for every caller of
    /// `install::starts_elevated`.
    #[test]
    fn our_token_elevation_agrees_with_the_old_registry_probe() {
        use winreg::RegKey;
        use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_SET_VALUE};
        let writable = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags("SOFTWARE", KEY_SET_VALUE)
            .is_ok();
        assert_eq!(own_token_elevated(), Some(writable));
    }

    #[test]
    fn a_token_user_answer_decodes_its_sid() {
        // S-1-5-21-1-2-3-1001: revision 1, five sub-authorities.
        let sid: [u8; 28] = [
            1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 0xE9, 3, 0, 0,
        ];
        let mut buf = [0u64; TOKEN_USER_WORDS];
        let base = buf.as_ptr() as usize;
        let mut bytes = written_bytes(&buf, u32::MAX);
        let at = size_of::<TOKEN_USER>();
        bytes[..size_of::<usize>()].copy_from_slice(&(base + at).to_ne_bytes());
        bytes[at..at + sid.len()].copy_from_slice(&sid);
        for (word, chunk) in buf.iter_mut().zip(bytes.as_chunks::<8>().0) {
            *word = u64::from_ne_bytes(*chunk);
        }
        let written = u32::try_from(at + sid.len()).unwrap();
        assert_eq!(user_sid(&buf, written).as_deref(), Some(&sid[..]));
        assert_eq!(user_sid(&buf, written - 1), None, "a SID cut short");
        assert_eq!(user_sid(&buf, 4), None);
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    /// std's quoting (`Command::args` on Windows): the program always quoted, an argument only when it is
    /// empty or holds a blank, a `"` escaped, backslashes doubled only before a quote.
    #[test]
    fn the_command_line_quotes_as_std_does() {
        let line = command_line(
            OsStr::new(r"C:\a b\x.exe"),
            &["/c", "a b", "", r#"q"x"#, r"tail\", r"sp ace\", r#"b\"q"#],
        )
        .unwrap();
        assert_eq!(
            line,
            wide("\"C:\\a b\\x.exe\" /c \"a b\" \"\" q\\\"x tail\\ \"sp ace\\\\\" b\\\\\\\"q\0")
        );
        assert!(command_line(OsStr::new(r#"C:\"x.exe"#), &[]).is_err());
        assert!(command_line(OsStr::new(r"C:\x.exe"), &["a\0b"]).is_err());
    }

    #[test]
    fn the_environment_block_is_sorted_case_blind_and_double_nul_terminated() {
        let var = |name: &str, value: &str| (name.to_owned(), OsString::from(value));
        let vars = [var("b", "2"), var("A", "1"), var("B", "3")];
        assert_eq!(environment_block(&vars).unwrap(), wide("A=1\0B=3\0\0"));
        assert_eq!(environment_block(&[]).unwrap(), [0, 0]);
        assert!(environment_block(&[var("a=b", "1")]).is_err());
        assert!(environment_block(&[var("", "1")]).is_err());
        assert!(environment_block(&[var("a", "1\0x")]).is_err());
    }

    fn cmd() -> std::path::PathBuf {
        let root = crate::base::paths::process_env("SystemRoot").unwrap();
        Path::new(&root).join(r"System32\cmd.exe")
    }

    fn root_var() -> [(String, OsString); 1] {
        [(
            "SystemRoot".to_owned(),
            crate::base::paths::process_env("SystemRoot")
                .unwrap()
                .into(),
        )]
    }

    /// `pipe` read to its end on a thread: its text, or `None` when it is still open after `limit` (a test
    /// that would otherwise hang fails instead).
    fn read_within(mut pipe: io::PipeReader, limit: std::time::Duration) -> Option<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut pipe, &mut text);
            let _ = tx.send(text);
        });
        rx.recv_timeout(limit).ok()
    }

    /// The child runs (never left suspended), in the folder and with exactly the variables given, its output
    /// reaches the pipes and its exit code the wait.
    #[test]
    fn a_child_born_in_its_job_runs_and_its_output_is_captured() {
        let dir = crate::base::fsx::testdir::TestDir::new("job-spawn-run");
        let vars = [
            root_var()[0].clone(),
            ("JOB_TEST_VAR".to_owned(), OsString::from("a b")),
        ];
        let child = spawn_in_job(
            &cmd(),
            &["/d", "/c", "echo %JOB_TEST_VAR%& cd & echo err>&2& exit 7"],
            &vars,
            dir.path(),
            0x0800_0000,
        )
        .unwrap();
        let JobChild {
            process,
            job,
            stdout,
            stderr,
        } = child;
        let limit = std::time::Duration::from_secs(10);
        let out = read_within(stdout, limit);
        let err = read_within(stderr, limit);
        // Before the assertions: a child still running dies with its job, so a failure never hangs.
        drop(job);
        assert_eq!(wait_for_exit(&process).unwrap(), 7);
        assert_eq!(out, Some(format!("a b\r\n{}\r\n", dir.path().display())));
        assert_eq!(err.as_deref().map(str::trim_end), Some("err"));
    }

    /// Closing the job's handle ends the child at once (kill-on-close): it was in the job from its start.
    #[test]
    fn the_child_dies_when_its_job_closes() {
        let dir = crate::base::fsx::testdir::TestDir::new("job-spawn-close");
        let ping = Path::new(&crate::base::paths::process_env("SystemRoot").unwrap())
            .join(r"System32\PING.EXE")
            .display()
            .to_string();
        let script = format!("{ping} -n 60 127.0.0.1");
        let child = spawn_in_job(
            &cmd(),
            &["/d", "/c", &script],
            &root_var(),
            dir.path(),
            0x0800_0000,
        )
        .unwrap();
        let started = std::time::Instant::now();
        drop(child.job);
        wait_for_exit(&child.process).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        // The ping it started was in the job too: nothing holds the pipe any more.
        let mut rest = Vec::new();
        std::io::Read::read_to_end(&mut &child.stdout, &mut rest).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    /// The handle list: an inheritable handle of ours that the list does not name never reaches the child. A
    /// marker pipe's write end is made inheritable; once ours is closed the pipe ends at once while the child
    /// (and the ping it waits on) still run, which it would not if they held a copy.
    #[test]
    fn only_the_listed_handles_are_inherited() {
        let dir = crate::base::fsx::testdir::TestDir::new("job-spawn-handles");
        let (marker, marker_end) = io::pipe().unwrap();
        make_inheritable(marker_end.as_handle()).unwrap();
        let ping = Path::new(&crate::base::paths::process_env("SystemRoot").unwrap())
            .join(r"System32\PING.EXE")
            .display()
            .to_string();
        let script = format!("{ping} -n 30 127.0.0.1 >nul");
        let child = spawn_in_job(
            &cmd(),
            &["/d", "/c", &script],
            &root_var(),
            dir.path(),
            0x0800_0000,
        )
        .unwrap();
        // The child's exit, watched on a thread: proof it still runs once the marker pipe has ended.
        let process = child.process.try_clone().unwrap();
        let (tx, exited) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(wait_for_exit(&process));
        });
        drop(marker_end);
        let ended = read_within(marker, std::time::Duration::from_secs(5));
        let still_running = exited
            .recv_timeout(std::time::Duration::from_millis(500))
            .is_err();
        drop(child.job);
        assert_eq!(
            ended.as_deref(),
            Some(""),
            "the child holds the marker pipe: an unlisted handle was inherited"
        );
        assert!(
            still_running,
            "the child had exited, so the ended pipe proves nothing"
        );
    }

    #[test]
    fn a_missing_program_is_not_found() {
        let dir = crate::base::fsx::testdir::TestDir::new("job-spawn-missing");
        let err = spawn_in_job(&dir.path().join("nope.exe"), &[], &[], dir.path(), 0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    /// An adapter answer laid out in a word buffer as `GetAdaptersAddresses` lays it out: each adapter, then its
    /// unicast entries, then their socket addresses, every pointer into the same buffer.
    struct Layout {
        bytes: Vec<u8>,
    }

    impl Layout {
        fn put(&mut self, at: usize, value: &[u8]) {
            self.bytes[at..at + value.len()].copy_from_slice(value);
        }
        fn words(&self) -> Vec<u64> {
            self.bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|c| u64::from_ne_bytes(*c))
                .collect()
        }
    }

    type Adapter<'a> = (u32, bool, bool, &'a [([u8; 4], u8)]);

    /// `(if_type, up, mac, [(ip, prefix)])` per adapter, chained in order; `stray` points the last adapter's
    /// `Next` outside the buffer.
    fn adapters(list: &[Adapter<'_>], stray: bool) -> Vec<u64> {
        let a = size_of::<IP_ADAPTER_ADDRESSES_LH>().next_multiple_of(8);
        let u = size_of::<IP_ADAPTER_UNICAST_ADDRESS_LH>().next_multiple_of(8);
        let sa = size_of::<SOCKADDR_IN>().next_multiple_of(8);
        let per = |n: usize| a + n * (u + sa);
        let total: usize = list.iter().map(|(_, _, _, ips)| per(ips.len())).sum();
        let mut buf = vec![0u64; total / 8];
        let base = buf.as_ptr() as usize;
        let mut layout = Layout {
            bytes: written_bytes(&buf, u32::MAX),
        };
        let mut at = 0;
        for (i, (if_type, up, mac, ips)) in list.iter().enumerate() {
            let start = at;
            layout.put(
                start + offset_of!(IP_ADAPTER_ADDRESSES_LH, IfType),
                &if_type.to_ne_bytes(),
            );
            let status: i32 = if *up { IfOperStatusUp } else { 2 };
            layout.put(
                start + offset_of!(IP_ADAPTER_ADDRESSES_LH, OperStatus),
                &status.to_ne_bytes(),
            );
            let mac_len: u32 = if *mac { 6 } else { 0 };
            layout.put(
                start + offset_of!(IP_ADAPTER_ADDRESSES_LH, PhysicalAddressLength),
                &mac_len.to_ne_bytes(),
            );
            let mut entry = start + a;
            if !ips.is_empty() {
                layout.put(
                    start + offset_of!(IP_ADAPTER_ADDRESSES_LH, FirstUnicastAddress),
                    &(base + entry).to_ne_bytes(),
                );
            }
            for (j, (ip, prefix)) in ips.iter().enumerate() {
                let sockaddr = entry + u;
                let field = offset_of!(IP_ADAPTER_UNICAST_ADDRESS_LH, Address)
                    + offset_of!(SOCKET_ADDRESS, lpSockaddr);
                layout.put(entry + field, &(base + sockaddr).to_ne_bytes());
                let length = i32::try_from(size_of::<SOCKADDR_IN>()).unwrap();
                layout.put(
                    entry
                        + offset_of!(IP_ADAPTER_UNICAST_ADDRESS_LH, Address)
                        + offset_of!(SOCKET_ADDRESS, iSockaddrLength),
                    &length.to_ne_bytes(),
                );
                layout.put(
                    entry + offset_of!(IP_ADAPTER_UNICAST_ADDRESS_LH, OnLinkPrefixLength),
                    &[*prefix],
                );
                layout.put(
                    sockaddr + offset_of!(SOCKADDR_IN, sin_family),
                    &AF_INET.to_ne_bytes(),
                );
                layout.put(sockaddr + offset_of!(SOCKADDR_IN, sin_addr), ip);
                let following = sockaddr + sa;
                if j + 1 < ips.len() {
                    layout.put(
                        entry + offset_of!(IP_ADAPTER_UNICAST_ADDRESS_LH, Next),
                        &(base + following).to_ne_bytes(),
                    );
                }
                entry = following;
            }
            at = start + per(ips.len());
            let end = i + 1 == list.len();
            let next = match (end, stray) {
                (false, _) => base + at,
                (true, true) => base + total + 4096,
                (true, false) => 0,
            };
            layout.put(
                start + offset_of!(IP_ADAPTER_ADDRESSES_LH, Next),
                &next.to_ne_bytes(),
            );
        }
        for (word, value) in buf.iter_mut().zip(layout.words()) {
            *word = value;
        }
        buf
    }

    /// Up adapters with a MAC give their IPv4 addresses and prefixes; loopback, tunnels, down adapters and
    /// MAC-less ones (wintun) give none; a pointer out of the buffer ends the walk.
    #[test]
    fn an_adapter_answer_decodes_only_up_hardware_adapters_inside_its_bytes() {
        let wifi: &[([u8; 4], u8)] = &[([192, 168, 1, 42], 24), ([10, 0, 0, 5], 8)];
        let buf = adapters(
            &[
                (
                    IF_TYPE_SOFTWARE_LOOPBACK,
                    true,
                    true,
                    &[([127, 0, 0, 1], 8)],
                ),
                (71, true, true, wifi),
                (IF_TYPE_TUNNEL, true, true, &[([10, 9, 9, 9], 32)]),
                (53, true, false, &[([198, 18, 0, 1], 15)]),
                (6, false, true, &[([172, 16, 0, 2], 16)]),
                (6, true, true, &[([172, 20, 10, 2], 28)]),
            ],
            true,
        );
        assert_eq!(
            walk_adapters(&buf),
            [
                (Ipv4Addr::new(192, 168, 1, 42), 24),
                (Ipv4Addr::new(10, 0, 0, 5), 8),
                (Ipv4Addr::new(172, 20, 10, 2), 28),
            ]
        );
        assert_eq!(
            walk_adapters(&[0u64; 4]),
            [],
            "a buffer too small for one adapter"
        );

        // One up adapter with one address, then each fault patched into it, in place (the buffer, and so every
        // pointer in it, stays where it is). Offsets as `adapters` lays them out.
        let one: &[Adapter<'_>] = &[(6, true, true, &[([192, 168, 0, 9], 24)])];
        let patched = |at: usize, value: &dyn Fn(usize, usize) -> Vec<u8>| {
            let mut buf = adapters(one, false);
            let (base, end) = (buf.as_ptr() as usize, buf.len() * size_of::<u64>());
            let mut bytes = written_bytes(&buf, u32::MAX);
            let value = value(base, end);
            bytes[at..at + value.len()].copy_from_slice(&value);
            for (word, chunk) in buf.iter_mut().zip(bytes.as_chunks::<8>().0) {
                *word = u64::from_ne_bytes(*chunk);
            }
            buf
        };
        let entry = size_of::<IP_ADAPTER_ADDRESSES_LH>().next_multiple_of(8);
        let socket = entry + offset_of!(IP_ADAPTER_UNICAST_ADDRESS_LH, Address);
        assert_eq!(
            walk_adapters(&adapters(one, false)),
            [(Ipv4Addr::new(192, 168, 0, 9), 24)]
        );
        let outside = patched(
            socket + offset_of!(SOCKET_ADDRESS, lpSockaddr),
            &|base, end| (base + end + 4096).to_ne_bytes().to_vec(),
        );
        assert_eq!(
            walk_adapters(&outside),
            [],
            "a socket address outside the buffer"
        );
        let short = patched(
            socket + offset_of!(SOCKET_ADDRESS, iSockaddrLength),
            &|_, _| 8i32.to_ne_bytes().to_vec(),
        );
        assert_eq!(walk_adapters(&short), [], "a short iSockaddrLength");
        let past_end = patched(
            offset_of!(IP_ADAPTER_ADDRESSES_LH, FirstUnicastAddress),
            &|base, end| (base + end - 8).to_ne_bytes().to_vec(),
        );
        assert_eq!(
            walk_adapters(&past_end),
            [],
            "an entry that starts inside but runs past the end"
        );
        let cycle = patched(offset_of!(IP_ADAPTER_ADDRESSES_LH, Next), &|base, _| {
            base.to_ne_bytes().to_vec()
        });
        assert_eq!(
            walk_adapters(&cycle).len(),
            MAX_ADAPTERS,
            "a Next cycle ends at the walk's bound (the hint dedups the repeats)"
        );
    }

    /// The real list: a runner has at least one connected adapter, never the loopback address.
    #[test]
    fn this_computer_lists_its_adapter_addresses() {
        let listed = adapter_networks();
        assert!(!listed.is_empty(), "no adapter listed");
        for (ip, prefix) in listed {
            assert!(
                !ip.is_loopback() && !ip.is_unspecified() && prefix <= 32,
                "{ip}/{prefix}"
            );
        }
    }

    /// What a static import of iphlpapi.dll would add to every hook start: one load of it (and what it loads)
    /// into a process that has none of it, median of 21. Measured by loading and freeing it, never through the
    /// adapter list's own loader (which never frees). The CI log carries the numbers (NOM-347).
    #[test]
    #[ignore = "a measurement: engine-windows CI runs it with the hook_lookups_timing filter"]
    #[expect(unsafe_code, reason = "the audited load-cost measurement, NOM-347")]
    #[expect(
        clippy::print_stderr,
        reason = "the measurement is the point: the CI log carries it"
    )]
    fn hook_lookups_timing_iphlpapi_load() {
        use std::time::{Duration, Instant};
        use windows_sys::Win32::Foundation::FreeLibrary;
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        let name: Vec<u16> = "iphlpapi.dll\0".encode_utf16().collect();
        // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call; it only looks the module up.
        let already = !unsafe { GetModuleHandleW(name.as_ptr()) }.is_null();
        let mut runs: Vec<Duration> = (0..21)
            .map(|_| {
                let start = Instant::now();
                // SAFETY: as in `get_adapters_addresses`: a NUL-terminated name, a null file handle, System32 only.
                let module = unsafe {
                    LoadLibraryExW(
                        name.as_ptr(),
                        std::ptr::null_mut(),
                        LOAD_LIBRARY_SEARCH_SYSTEM32,
                    )
                };
                let took = start.elapsed();
                assert!(!module.is_null(), "iphlpapi.dll did not load");
                // SAFETY: `module` was loaded just above and is freed once; nothing took anything from it.
                assert_ne!(unsafe { FreeLibrary(module) }, 0);
                took
            })
            .collect();
        let first = runs[0];
        runs.sort();
        eprintln!(
            "iphlpapi.dll load (NOM-347): first {first:?}, min {:?}, median {:?}, max {:?} over {} loads; already loaded before: {already}",
            runs[0],
            runs[runs.len() / 2],
            runs[runs.len() - 1],
            runs.len()
        );
    }
}
