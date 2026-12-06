//! Process facts on Windows: NOT BUILT YET (NOM-321 builds them from a vetted crate). Every call answers
//! "unknown" in the shape its contract already has for an unreadable process (`None`, an empty list), so a
//! caller does what it does for a process it may not look at, and never acts on a made-up fact.

use std::path::PathBuf;

use super::{Pid, Proc, TtyDev};

pub(super) fn process(_pid: Pid) -> Option<Proc> {
    None
}

pub(super) fn all_processes() -> Vec<Proc> {
    Vec::new()
}

pub(super) fn command_line(_pid: Pid) -> Option<String> {
    None
}

pub(super) fn all_command_lines() -> Vec<(Pid, String)> {
    Vec::new()
}

pub(super) fn terminal_command_lines() -> Vec<(Pid, String)> {
    Vec::new()
}

pub(super) fn cwd(_pid: Pid) -> Option<PathBuf> {
    None
}

pub(super) fn open_files(_pid: Pid) -> Vec<PathBuf> {
    Vec::new()
}

pub(super) fn tty_name(_dev: TtyDev) -> Option<String> {
    None
}
