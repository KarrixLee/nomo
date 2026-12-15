//! `nomo-desktop`: Nomo Desktop, the companion program (NOM-338). While this computer is paired it keeps the
//! helper running and starts it again when it stops ([`nomo::desktop::keeper`]). Quitting it never stops,
//! signals or unpairs the helper; the helper just goes back to stopping when idle.
//!
//! Its own binary, never part of `nomo`: the menu bar icon (NOM-337) links `AppKit`, and the tray icon (NOM-339)
//! user32/shell32, which every hook start would pay for (NOM-244). Windows: a GUI-subsystem program, so a start
//! at sign-in opens no console window.

#![cfg_attr(windows, windows_subsystem = "windows")]

use nomo::base::clock::Clock;
use nomo::base::paths::{StatePaths, process_env};
use nomo::base::seams::Seams;
use nomo::base::trace::TraceFile;
use nomo::desktop::{self, login_item};

#[cfg(target_os = "macos")]
mod app_service;
#[cfg(windows)]
mod run_key;
#[cfg(any(target_os = "macos", windows))]
mod tray;

fn main() {
    // Windows (NOM-328): no child of ours inherits the pipes our starter handed us (`base::no_inherit`). First,
    // while this is the only thread.
    #[cfg(windows)]
    nomo::base::no_inherit::keep_std_handles_from_children();
    // The release workflows' check that they never ship a developer's build, as `nomo --dev-build`: exit 1 for
    // a release (NOM-388). Before anything else, so it never claims the companion or touches the state folder.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == "--dev-build")
    {
        std::process::exit(i32::from(!nomo::hook::shim_upkeep::DEV_BUILD));
    }
    let paths = StatePaths::from_env(&process_env).anchored();
    // The state-folder guard every `nomo` entry passes first (plan D93, D94): never a linked, foreign or
    // world-writable folder. Nothing is written there then, not even a trace line.
    if paths
        .guard(Seams::from_env(&process_env).state_uid())
        .is_err()
    {
        return;
    }
    // A long-lived process never keeps the folder it was started in (RUST-STYLE 6): the state folder, as the
    // helper does, so the helper it starts inherits that too.
    let _ = nomo::base::fsx::create_private_dir_all(paths.root());
    // From here on, a state folder removed under us (an uninstall) is never made again (D88).
    nomo::base::fsx::keep_state_root(paths.root());
    let _ = std::env::set_current_dir(paths.root());
    let trace = TraceFile::new(paths.session_trace());
    let _claim = match desktop::claim_companion(&paths) {
        Ok(claim) => claim,
        Err(why) => return note(&trace, "not-started", why.as_str()),
    };
    // Windows: a newer companion asks this one to quit with `companion.stop` (Unix: SIGTERM). The tray icon
    // goes first, on its own thread.
    #[cfg(windows)]
    let _stop_watch = desktop::exit_when_asked_to_stop(&paths, tray::quit_soon);
    let Some(engine) = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(desktop::engine_beside)
    else {
        return note(&trace, "not-started", "no-engine-path");
    };
    #[cfg(any(target_os = "macos", windows))]
    if !Seams::from_env(&process_env)
        .disabled
        .contains(&nomo::base::seams::Service::Icon)
    {
        // The keeper blocks in the OS; the main thread belongs to the icon (AppKit's run loop, the Win32
        // message loop). The update schedule (Windows) stays the keeper's, as before.
        let keeper = {
            let (paths, engine) = (paths.clone(), engine.clone());
            std::thread::Builder::new()
                .name("nomo-keeper".to_owned())
                .spawn(move || keep(&paths, &engine))
        };
        match keeper {
            // Returns only when the icon could not be shown (traced): the keeper thread goes on alone.
            Ok(keeper) => {
                tray::run(paths, engine);
                let _ = keeper.join();
                return;
            }
            Err(e) => note(&trace, "no-icon", &e.kind().to_string()),
        }
    }
    keep(&paths, &engine);
}

/// Keep the helper running, forever, and start at login in line with the rule: the Run key on Windows when
/// this is the installed companion (NOM-328), `SMAppService` when this is the Mac app's (NOM-341). Both installed
/// companions also check for their own signed update about daily (NOM-368; the Mac app since NOM-341 slice 8):
/// `engine` is then `<install>\nomo.exe`, or the app's `Contents/MacOS/nomo`.
fn keep(paths: &StatePaths, engine: &std::path::Path) -> ! {
    #[cfg(windows)]
    if let Some(mut run_key) = run_key::RunKey::for_installed_companion() {
        // The copies the last install renamed aside: its own prune ran while the old pair still ran from them.
        if let Some(dir) = engine.parent() {
            desktop::update::prune_old_copies_at_start(paths, dir);
        }
        // Held for the companion's life: dropping it would end the schedule.
        let _updates = desktop::update_schedule::start(paths, engine, &process_env);
        desktop::keeper::keep_helper_running(paths, engine, &mut run_key)
    }
    #[cfg(target_os = "macos")]
    if let Some(mut app) = app_service::AppService::for_bundled_companion(paths) {
        // Held for the companion's life: dropping it would end the schedule.
        let _updates = desktop::update_schedule::start(paths, engine, &process_env);
        desktop::keeper::keep_helper_running(paths, engine, &mut app)
    }
    desktop::keeper::keep_helper_running(paths, engine, &mut login_item::Unsupported)
}

/// `{event:"desktop",result,why}`: why this Nomo Desktop exits at start.
fn note(trace: &TraceFile, result: &str, why: &str) {
    #[derive(serde::Serialize)]
    struct Line<'a> {
        event: &'static str,
        result: &'a str,
        why: &'a str,
    }
    trace.write(
        Clock::real().now(),
        &Line {
            event: "desktop",
            result,
            why,
        },
    );
}
