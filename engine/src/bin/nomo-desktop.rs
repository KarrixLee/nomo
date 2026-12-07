//! `nomo-desktop`: Nomo Desktop, the companion program (NOM-338). While this computer is paired it keeps the
//! helper running and starts it again when it stops ([`nomo::desktop::keeper`]). Quitting it never stops,
//! signals or unpairs the helper; the helper just goes back to stopping when idle.
//!
//! Its own binary, never part of `nomo`: the menu bar icon (NOM-337) links `AppKit`, which every hook start
//! would pay for (NOM-244). Windows: a GUI-subsystem program, so a start at sign-in opens no console window.

#![cfg_attr(windows, windows_subsystem = "windows")]

use nomo::base::paths::{StatePaths, process_env};
use nomo::base::seams::Seams;
use nomo::desktop::{self, login_item};

fn main() {
    let paths = StatePaths::from_env(&process_env).anchored();
    // The state-folder guard every `nomo` entry passes first (plan D93, D94): never a linked, foreign or
    // world-writable folder.
    if paths
        .guard(Seams::from_env(&process_env).state_uid())
        .is_err()
    {
        return;
    }
    // A long-lived process never keeps the folder it was started in (RUST-STYLE 6): the state folder, as the
    // helper does, so the helper it starts inherits that too.
    let _ = nomo::base::fsx::create_private_dir_all(paths.root());
    let _ = std::env::set_current_dir(paths.root());
    let Some(_claim) = desktop::claim_companion(&paths) else {
        return; // another Nomo Desktop keeps the slot
    };
    let Some(engine) = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(desktop::engine_beside)
    else {
        return;
    };
    // The OS login-item calls come with the Mac app (NOM-341) and the Windows Run key (NOM-328).
    desktop::keeper::keep_helper_running(&paths, &engine, &mut login_item::Unsupported);
}
