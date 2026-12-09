//! macOS argv from the kernel: `sysctl(CTL_KERN, KERN_PROCARGS2, pid)`. THE ONE PLACE in the engine with
//! `unsafe` (owner decision, NOM-227; engine/RUST-STYLE.md section 4): a single audited block around one
//! FFI call, isolated in [`sysctl_procargs2`]. Everything else here is safe, pure and fuzzed.
//!
//! Why it exists: no vetted crate reads another process's argv safely (`libproc` has no argv call, the
//! `sysctl` crate cannot address the pid-suffixed OID, and `sysinfo` drops empty arguments and then reads
//! environment strings as argv, which could put secrets into records and traces). Spawning `/bin/ps` per
//! lookup costs ~1.4 ms on a hook that budgets ~1.5 ms for all its work.
//!
//! What the kernel returns (`KERN_PROCARGS2`, never the older `KERN_PROCARGS`, which lacks `argc`):
//!
//! ```text
//! [argc: i32 native-endian][exec_path\0][\0 padding…][argv[0]\0]…[argv[argc-1]\0][envp…\0][apple…\0]
//! ```
//!
//! Only `argc` strings are ever taken; the environment that follows is never read, returned or logged.
//!
//! Permissions: the kernel answers only for processes of our own effective uid (EINVAL/EPERM otherwise,
//! ESRCH for a gone pid). Those lookups read as "no command line" (`None`): there is no `/bin/ps`
//! fallback, on the hook path or anywhere, and nothing the engine matches is another user's process
//! (the helper identity check treats a foreign-uid pidfile holder as absent for the same reason).

use std::io;

use super::Pid;

/// `ARG_MAX` from `<sys/syslimits.h>` (`1024 * 1024` on every macOS the engine supports), which the kernel
/// reports as `kern.argmax`; `execve` refuses a larger argument area.
const ARG_MAX: usize = 1024 * 1024;

/// The lookup buffer: exactly `ARG_MAX` plus the 4-byte `argc` word, the largest answer there can be.
/// Measured on macOS 27 (NOM-227), and both limits matter:
/// - NEVER smaller: given a short buffer XNU returns the TAIL of the area (environment strings where argv
///   is expected), reporting the full buffer length as if nothing were cut;
/// - never larger: XNU answers EINVAL for any buffer above `kern.argmax + 4`.
///
/// So an answer that fills the whole buffer is refused as possibly cut (a real one is always shorter: it
/// would need the entire argument area plus environment to be exactly `ARG_MAX` bytes).
pub const PROCARGS_BUF_LEN: usize = ARG_MAX + 4;

/// The most text one command line returns (bytes, cut at a character boundary). The kernel's area is at
/// most 1 MiB and `ps`-style escaping can grow a byte to four; matchers look at a few hundred bytes.
pub const ARGS_TEXT_MAX: usize = 256 * 1024;

/// A reusable argv reader: one zero-initialised buffer per table scan (or per single lookup).
#[derive(Debug)]
pub struct ArgvReader {
    buf: Vec<u8>,
}

impl Default for ArgvReader {
    fn default() -> Self {
        Self::new()
    }
}

impl ArgvReader {
    pub fn new() -> Self {
        // `vec![0; n]` maps zeroed pages lazily: the 1 MiB buffer costs no real memory until written.
        Self {
            buf: vec![0; PROCARGS_BUF_LEN],
        }
    }

    /// argv joined like `ps -o args=` (see [`super::join_args`]), capped at `max_text` bytes; `None` when
    /// the process is gone, belongs to another user, is a zombie, or its answer is malformed or cut.
    pub fn command_line(&mut self, pid: Pid, max_text: usize) -> Option<String> {
        let len = match sysctl_procargs2(pid.0, &mut self.buf) {
            Ok(len) => len,
            Err(e) => {
                if refusal_is_unexpected(e.raw_os_error(), pid) {
                    trace_unexpected_refusal_once(pid);
                }
                return None;
            }
        };
        if len >= self.buf.len() {
            return None; // possibly the tail of a larger area (see PROCARGS_BUF_LEN)
        }
        let args = parse_procargs2(self.buf.get(..len)?)?;
        let mut text = super::join_args(args.into_iter());
        if text.len() > max_text {
            let mut cut = max_text;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
        }
        Some(text)
    }
}

/// EINVAL for a process of our OWN effective uid is not "someone else's process": it means the kernel
/// refused the buffer, i.e. `kern.argmax` on this macOS is smaller than `ARG_MAX` (XNU answers EINVAL to
/// any buffer above `kern.argmax + 4`). Every argv on the machine would then read as absent, so it must
/// not be silent.
fn refusal_is_unexpected(errno: Option<i32>, pid: Pid) -> bool {
    errno == Some(libc::EINVAL) && own_process(pid)
}

fn own_process(pid: Pid) -> bool {
    match (super::process(pid), super::process(Pid::current())) {
        (Some(target), Some(me)) => !target.zombie && target.euid == me.euid,
        _ => false,
    }
}

/// One `session-trace.log` line per process. A process-wide latch is the honest shape: the condition is a
/// property of the machine, and repeating it for every lookup in a table scan would flood the log.
static UNEXPECTED_REFUSAL_TRACED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn trace_unexpected_refusal_once(pid: Pid) {
    use crate::base::paths::{StatePaths, process_env};
    #[derive(serde::Serialize)]
    struct Refusal {
        event: &'static str,
        target: u32,
        buffer: usize,
    }
    if UNEXPECTED_REFUSAL_TRACED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let now = crate::base::seams::Seams::from_env(&process_env)
        .clock
        .now();
    crate::base::trace::TraceFile::new(StatePaths::from_env(&process_env).session_trace()).write(
        now,
        &Refusal {
            event: "argv-sysctl-einval",
            target: pid.0,
            buffer: PROCARGS_BUF_LEN,
        },
    );
}

/// `sysctl(CTL_KERN, KERN_PROCARGS2, pid)` into `buf`; the byte count the kernel wrote.
///
/// One of the engine's two audited `unsafe` calls (RUST-STYLE section 4; the other is Windows-only,
/// `base/no_inherit.rs`). Audit notes: the block holds exactly one call; every pointer passed
/// is derived from a live Rust value owned by this frame (the 3-element `mib` array, the caller's
/// initialised buffer and its length, the in/out length); nothing is read back through a raw pointer
/// (no `from_raw_parts`, no `CStr::from_ptr`, no uninitialised memory): the result is the caller's own
/// slice, cut to the returned length.
#[allow(unsafe_code)]
fn sysctl_procargs2(pid: u32, buf: &mut [u8]) -> io::Result<usize> {
    let pid =
        libc::c_int::try_from(pid).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut mib: [libc::c_int; 3] = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut len: libc::size_t = buf.len();
    // SAFETY: `mib` is a valid array of exactly 3 `c_int`s and namelen is 3; `oldp` points to `buf`, an
    // initialised, exclusively borrowed region of `buf.len()` bytes, and `oldlenp` points to `len`, which
    // holds that same size, so the kernel writes at most `buf.len()` bytes into memory we own; `newp` is
    // null with `newlen` 0 (read-only query). All four live until the call returns.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(len.min(buf.len()))
}

/// XNU writes the exec path and its NUL, then pads the string area to a pointer boundary before argv[0]
/// (measured on every readable process of the owner's Mac, NOM-227: argv[0] is always at
/// `round_up(len(exec_path) + 1, 8)` from the start of the string area).
const STRING_AREA_ALIGN: usize = 8;

/// Parse a `KERN_PROCARGS2` answer into exactly its `argc` arguments (empty ones kept), as slices of
/// `data`. `None` for a negative or implausible `argc`, an exec path with no terminating NUL, padding
/// that is not all NUL, or an answer cut before the last argument's NUL. The environment after argv is
/// never touched.
///
/// argv[0] is taken at the ALIGNED offset after the exec path, not after "every NUL that follows it" as
/// `ps` does: with an empty argv[0] (`exec -a ""`) that rule swallows argv[0]'s own NUL as padding,
/// shifts every argument by one and returns the first environment string as the last argument, which
/// could put a secret into a record or a trace (plan 5.6 D17; `ps` leaks the same way).
pub fn parse_procargs2(data: &[u8]) -> Option<Vec<&[u8]>> {
    let declared = i32::from_ne_bytes(data.get(..4)?.try_into().ok()?);
    let count = usize::try_from(declared).ok()?;
    let rest = data.get(4..)?;
    // Each argument needs at least its NUL: more arguments than bytes is not a real answer.
    if count > rest.len() {
        return None;
    }
    let path_end = rest.iter().position(|b| *b == 0)?;
    if count == 0 {
        return Some(Vec::new());
    }
    let argv_start = (path_end + 1).checked_next_multiple_of(STRING_AREA_ALIGN)?;
    // Everything between the exec path and argv[0] must be NUL padding; any other layout is refused.
    if !rest.get(path_end..argv_start)?.iter().all(|b| *b == 0) {
        return None;
    }
    let mut cursor = rest.get(argv_start..)?;
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        let end = cursor.iter().position(|b| *b == 0)?;
        args.push(cursor.get(..end)?);
        cursor = cursor.get(end + 1..)?;
    }
    Some(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(argc: i32, body: &[u8]) -> Vec<u8> {
        let mut v = argc.to_ne_bytes().to_vec();
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn exact_argc_with_empties_and_never_the_environment() {
        let data = answer(
            4,
            &body(
                b"/bin/sh",
                b"sh\0-c\0\0x y\0HOME=/secret\0PATH=/p\0ptr_munge=\0",
            ),
        );
        let args = parse_procargs2(&data).unwrap();
        assert_eq!(args, [&b"sh"[..], b"-c", b"", b"x y"]);
        let env_start = data.windows(4).position(|w| w == b"HOME").unwrap();
        for arg in &args {
            let offset = arg.as_ptr() as usize - data.as_ptr() as usize;
            assert!(
                offset + arg.len() < env_start,
                "an argument reached into the environment"
            );
        }
    }

    /// The exec path and its NUL are padded to an 8-byte boundary of the string area; argv[0] starts there.
    fn body(exec_path: &[u8], argv_and_env: &[u8]) -> Vec<u8> {
        let mut v = exec_path.to_vec();
        v.push(0);
        while !v.len().is_multiple_of(8) {
            v.push(0);
        }
        v.extend_from_slice(argv_and_env);
        v
    }

    #[test]
    fn argv0_is_taken_at_the_aligned_offset() {
        for path in [
            &b"/x"[..],
            b"/bin/sleep",
            b"/bin/slee",
            b"/1234567",
            b"/12345678",
        ] {
            assert_eq!(
                parse_procargs2(&answer(2, &body(path, b"a\0b\0ENV=1\0"))).unwrap(),
                [&b"a"[..], b"b"],
                "{path:?}"
            );
        }
    }

    /// The live leak (review re-check): `exec -a "" /bin/sleep 9` with `SECRETX=hunter2` in the
    /// environment. Skipping every NUL after the path swallows argv[0]'s NUL, shifts the arguments and
    /// returns the first environment string as the last argument. ps does exactly that (plan 5.6 D17).
    #[test]
    fn an_empty_argv0_never_shifts_the_environment_into_argv() {
        let data = answer(2, &body(b"/bin/sleep", b"\0" /* argv[0] = "" */));
        let mut data = data;
        data.extend_from_slice(b"9\0SECRETX=hunter2\0");
        assert_eq!(parse_procargs2(&data).unwrap(), [&b""[..], b"9"]);
    }

    #[test]
    fn anything_but_nul_padding_before_argv0_is_refused() {
        let mut bad = b"/x\0\0\0Q\0\0".to_vec();
        bad.extend_from_slice(b"a\0");
        assert_eq!(
            parse_procargs2(&answer(1, &bad)),
            None,
            "non-NUL byte in the padding"
        );
        assert_eq!(
            parse_procargs2(&answer(1, b"/x\0\0\0")),
            None,
            "cut inside the padding"
        );
    }

    #[test]
    fn malformed_answers_are_refused() {
        assert_eq!(parse_procargs2(&answer(0, b"/x\0")), Some(vec![]));
        assert_eq!(
            parse_procargs2(&answer(-1, b"/x\0a\0")),
            None,
            "negative argc"
        );
        assert_eq!(
            parse_procargs2(&answer(i32::MAX, b"/x\0a\0")),
            None,
            "huge argc"
        );
        assert_eq!(
            parse_procargs2(&answer(1, b"/x-without-nul")),
            None,
            "no NUL after exec path"
        );
        assert_eq!(
            parse_procargs2(&answer(2, &body(b"/x", b"a\0b"))),
            None,
            "cut inside the last argument"
        );
        assert_eq!(
            parse_procargs2(&answer(2, &body(b"/x", b"a\0"))),
            None,
            "fewer strings than argc"
        );
        assert_eq!(parse_procargs2(&[1, 0]), None, "shorter than argc itself");
        assert_eq!(parse_procargs2(&[]), None);
    }

    #[test]
    fn this_process_reads_its_own_argv() {
        let mut reader = ArgvReader::new();
        let line = reader.command_line(Pid::current(), ARGS_TEXT_MAX).unwrap();
        let exe = std::env::current_exe().unwrap();
        assert!(
            line.contains(exe.file_name().unwrap().to_str().unwrap()),
            "{line}"
        );
        assert_eq!(
            reader.command_line(Pid(1), ARGS_TEXT_MAX),
            None,
            "another user's process (launchd)"
        );
        let capped = reader.command_line(Pid::current(), 5).unwrap();
        assert!(capped.len() <= 5);
    }

    /// A live process started with an empty argv[0] and a secret in its environment: the secret never
    /// reaches the command line, and the real arguments are all there.
    #[test]
    fn a_live_empty_argv0_does_not_leak_the_environment() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("/bin/sleep")
            .arg0("")
            .arg("9")
            .env_clear()
            .env("SECRETX", "hunter2")
            .spawn()
            .unwrap();
        let mut named = std::process::Command::new("/bin/sleep")
            .arg0("sleepy")
            .arg("9")
            .env_clear()
            .env("SECRETX", "hunter2")
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(80));
        let mut reader = ArgvReader::new();
        let empty = reader.command_line(Pid(child.id()), ARGS_TEXT_MAX);
        let normal = reader.command_line(Pid(named.id()), ARGS_TEXT_MAX);
        let _ = (child.kill(), named.kill(), child.wait(), named.wait());
        assert_eq!(
            empty.as_deref(),
            Some(" 9"),
            "an empty argv[0], then 9; never SECRETX"
        );
        assert_eq!(normal.as_deref(), Some("sleepy 9"));
    }

    /// Whole table: wherever argv[0] is non-empty, the aligned rule and `ps`'s skip-every-NUL rule read
    /// the same arguments (they can only differ when argv[0] is empty, which is the leak D17 closes).
    #[test]
    fn the_aligned_rule_agrees_with_the_skip_rule_whenever_argv0_is_set() {
        fn skip_all_rule(data: &[u8]) -> Option<Vec<&[u8]>> {
            let count =
                usize::try_from(i32::from_ne_bytes(data.get(..4)?.try_into().ok()?)).ok()?;
            let rest = data.get(4..)?;
            let path_end = rest.iter().position(|b| *b == 0)?;
            let mut cursor = rest.get(path_end..)?;
            cursor = cursor.get(cursor.iter().take_while(|b| **b == 0).count()..)?;
            let mut args = Vec::new();
            for _ in 0..count {
                let end = cursor.iter().position(|b| *b == 0)?;
                args.push(cursor.get(..end)?);
                cursor = cursor.get(end + 1..)?;
            }
            Some(args)
        }
        let mut buf = vec![0u8; PROCARGS_BUF_LEN];
        let mut compared = 0;
        for proc in crate::base::procs::all_processes() {
            let Ok(len) = sysctl_procargs2(proc.pid.0, &mut buf) else {
                continue;
            };
            let data = &buf[..len];
            let Some(aligned) = parse_procargs2(data) else {
                panic!("pid {}: the aligned rule refused a real answer", proc.pid.0)
            };
            if aligned.first().is_some_and(|a0| !a0.is_empty()) {
                assert_eq!(Some(aligned), skip_all_rule(data), "pid {}", proc.pid.0);
                compared += 1;
            }
        }
        assert!(compared > 10, "{compared}");
    }

    /// EINVAL for one of our own processes (here forced with a buffer one byte over the limit) is the
    /// "kern.argmax shrank" signal and is traced once; EINVAL for another user's process is normal.
    #[test]
    fn an_unexpected_einval_is_recognised() {
        let mut too_big = vec![0u8; PROCARGS_BUF_LEN + 1];
        let err = sysctl_procargs2(std::process::id(), &mut too_big).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EINVAL));
        assert!(refusal_is_unexpected(err.raw_os_error(), Pid::current()));
        assert!(
            !refusal_is_unexpected(Some(libc::EINVAL), Pid(1)),
            "launchd is root's: a normal refusal"
        );
        assert!(!refusal_is_unexpected(Some(libc::ESRCH), Pid::current()));
    }

    #[test]
    fn the_buffer_covers_the_kernels_argument_limit() {
        let out = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.argmax"])
            .output()
            .unwrap();
        let argmax: usize = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        assert_eq!(
            argmax + 4,
            PROCARGS_BUF_LEN,
            "kern.argmax changed: the buffer must be exactly argmax + 4"
        );
    }
}
