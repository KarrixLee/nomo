//! One process read straight from the kernel by its pid on Windows (NOM-374): opened once with the least access
//! right there is (`PROCESS_QUERY_LIMITED_INFORMATION`), then asked for its pid and parent, start time, owner and
//! command line. No process-table snapshot and no shell32.
//!
//! Why it exists: sysinfo answers a one-pid question with a Toolhelp snapshot of EVERY process (~1.7 ms on a CI
//! runner, ~7 ms on a PC with 460 processes), and splits a command line with shell32's `CommandLineToArgvW`,
//! which loads shell32, user32, gdi32 and combase into the process. A paired hook asked three such questions (its
//! parent, the helper check, the drainer check): about 12 ms of a 20 ms hook on a runner (NOM-348). The
//! whole-table reads (the parent chain, the process list) stay on sysinfo, which needs the table anyway.
//!
//! The THIRD audited `unsafe` in the engine (owner decision 2026-12-11; RUST-STYLE section 4;
//! `tests/supply_chain.rs` counts it): [`read`] and [`own_token_elevated`] are the two functions that opt in, and
//! each of their blocks holds one FFI call with its `SAFETY` argument. Every call writes only into locals of [`read`] whose exact sizes it
//! passes, both handles are `OwnedHandle`s from the moment they exist (closed on every path, panics included),
//! and every answer is decoded by safe code that checks each offset and length against the bytes the kernel
//! said it wrote.
//!
//! Access: `PROCESS_QUERY_LIMITED_INFORMATION` is granted for most processes of other users and of higher
//! integrity too, so "it opened" never means "ours": the owner is the token's user SID, compared by the caller.
//! The command line comes from `NtQueryInformationProcess(ProcessCommandLineInformation)` (Windows 8.1+), which
//! copies the text for us: no read of the other process's memory, so no `PROCESS_VM_READ`.

use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessBasicInformation, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, FILETIME, HANDLE, NTSTATUS, STATUS_BUFFER_OVERFLOW,
    STATUS_BUFFER_TOO_SMALL, STATUS_INFO_LENGTH_MISMATCH, STATUS_PENDING, UNICODE_STRING,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY,
    TOKEN_USER, TokenElevation, TokenUser,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_BASIC_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION,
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
}

/// The largest answer [`ProcessCommandLineInformation`] can give: a `UNICODE_STRING` and its text, whose length
/// is a `u16` count of bytes. A first try fits every ordinary command line; a longer one is asked again once at
/// the size the kernel names, never past this.
const COMMAND_MAX_BYTES: usize = size_of::<UNICODE_STRING>() + 65_536;
const COMMAND_FIRST_WORDS: usize = 512;

/// `TOKEN_USER` and the largest SID there is: every `TokenUser` answer fits, so one call, no retry.
const TOKEN_USER_WORDS: usize =
    (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<u64>());

/// Read `pid` directly (see the module notes). `command_if_owner`: our own owner SID, to read the command line
/// too, of a process that SID owns only (another user's text is never copied into this process).
#[expect(unsafe_code, reason = "the audited one-pid read, NOM-374")]
pub(super) fn read(pid: u32, command_if_owner: Option<&[u8]>) -> Opened {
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

    let (mut created, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: `handle` is open; the four pointers are distinct `FILETIME` locals, each written once by the
    // kernel and alive until the call returns.
    let timed = unsafe {
        GetProcessTimes(
            handle,
            &raw mut created,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    } != 0;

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

    let command = (command_if_owner.is_some() && owner.as_deref() == command_if_owner)
        .then(|| {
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
        })
        .flatten();

    Opened::Read(Facts {
        parent: u32::try_from(basic.InheritedFromUniqueProcessId).unwrap_or(0),
        created: timed
            .then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)),
        owner,
        command,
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
}
