//! One process: argv, parent, tty, start time, cwd, open files; liveness. Kernel calls, never `ps`/`lsof`.

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
