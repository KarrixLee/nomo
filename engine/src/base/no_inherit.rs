//! Windows (NOM-328): our own stdin, stdout and stderr made non-inheritable, first thing in each binary's
//! `main` (single-threaded then, so no spawn races it).
//!
//! `CreateProcess` as std calls it (`bInheritHandles = TRUE`, no handle list) hands the child EVERY inheritable
//! handle of ours, not only the three it was given. The pipes a caller reads our output through (node, Claude
//! Code's hook runner, `$o = npx nomo-ai`) arrive here as our standard handles and stay inheritable, so a
//! helper or Nomo Desktop started from such a process would keep the caller's pipe open for days: the
//! caller never sees the end of our output and hangs. Unix has no such trap (std opens with `O_CLOEXEC`).
//!
//! The SECOND audited `unsafe` in the engine (RUST-STYLE section 4; `tests/supply_chain.rs` counts it): one
//! FFI call that clears a flag on a handle value, reading and writing no memory of ours. No vetted crate in
//! the tree exposes it safely. std's `CommandExt::inherit_handles(false)` (stable from Rust 1.101) is not used
//! in its place: it turns inheritance off for the whole `CreateProcess` call, while std still passes its
//! `Stdio::null()` handles in `STARTUPINFO`, which Windows allows only with inheritance on, so the child would
//! start with standard handle values that name nothing (or, later, whatever it opens).
//!
//! A child that SHOULD share our console still gets it: std passes `Stdio::inherit()` as a fresh inheritable
//! duplicate of the handle, never the handle itself.

use std::os::windows::io::AsRawHandle as _;

use windows_sys::Win32::Foundation::{
    HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
};

/// Clear the inherit flag of our three standard handles. Called first thing in `main` (both binaries), before
/// any thread or child exists. Idempotent and best-effort: a missing handle (a GUI program started with none)
/// is skipped, and a refused call changes nothing.
// ponytail: std handles only; any OTHER inheritable handle a parent passed us (through the C runtime's hidden
// table, or any handle it simply had marked inheritable) would still go along to our children. A handle list
// (as in `procs::windows_direct`) for our detached starts would close that.
#[expect(unsafe_code, reason = "the audited call, NOM-328")]
pub fn keep_std_handles_from_children() {
    let handles = [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ];
    for handle in handles {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // SAFETY: `SetHandleInformation` takes a handle VALUE and two flag words and touches no memory of
        // ours: no pointer is read or written. `handle` is the value this process holds as a standard handle,
        // which nothing in the engine closes; were it stale, it could only name ANOTHER handle of this process
        // (handle values are per process) or none (the call fails). The mask names only `HANDLE_FLAG_INHERIT`
        // and the value clears it, so the whole effect is bounded to clearing the inherit flag on one of our
        // own handles.
        let _ = unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}
