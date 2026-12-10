//! The menu bar icon and its menu (NOM-337), macOS. Everything here lives on the main thread: the icon is made
//! there, every menu action is sent back there (`DispatchQueue::main`), and Quit drops the icon there before
//! the process ends. The menu text is English only, and every action is also a `nomo` command, so nothing
//! here is the only way to do anything.
//!
//! The menu is rebuilt from [`menu::read`] when it opens and when the state folder changes (its doorbell),
//! and only when the facts changed. No timer: between those, nothing runs.

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use dispatch2::DispatchQueue;
use nomo::base::clock::Clock;
use nomo::base::paths::StatePaths;
use nomo::base::trace::TraceFile;
use nomo::base::watch::{Files, FolderWatch};
use nomo::desktop::login_item;
use nomo::desktop::menu::{self, Approvals, Facts, Link};
use nomo::hold::approvals::Switch;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use serde::Serialize;
use tray_icon::menu::{
    CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

const HELP_URL: &str = "https://docs.nomo.gg/sessions/troubleshooting";

/// A `nomo` command the menu started and is waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Busy {
    Pairing,
    Unpairing,
    Resetting,
}

/// What the menu shows: rebuilt only when this changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    facts: Facts,
    busy: Option<Busy>,
    /// The menu's last reset did not run (NOM-345: `reset.lock` stayed held, by another reset or by this
    /// Nomo Desktop's own stuck keeper), until the next reset from the menu.
    reset_failed: bool,
}

struct Tray {
    icon: TrayIcon,
    paths: StatePaths,
    engine: PathBuf,
    trace: TraceFile,
    busy: Option<Busy>,
    reset_failed: bool,
    shown: Option<View>,
    /// Rings [`refresh`] when the state folder changes; lives as long as the icon.
    _doorbell: Option<FolderWatch>,
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

/// Show the icon and run the app until Quit. Returns only when it cannot start (no main thread, no icon), so
/// the caller can go on keeping the helper running without one.
pub fn run(paths: StatePaths, engine: PathBuf) {
    let trace = TraceFile::new(paths.session_trace());
    let Some(mtm) = MainThreadMarker::new() else {
        return note(&trace, "no-icon", "not-main-thread");
    };
    let app = NSApplication::sharedApplication(mtm);
    // A menu bar app: no Dock icon, no app menu.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let facts = menu::read(&paths, Clock::real().now());
    let view = View {
        facts,
        busy: None,
        reset_failed: false,
    };
    let mut builder = TrayIconBuilder::new();
    // Without a glyph the item still shows (empty) and its menu still works; the trace says why.
    match glyph(facts.link) {
        Ok(glyph) => builder = builder.with_icon_templated(glyph),
        Err(why) => note(&trace, "glyph-failed", &why),
    }
    let icon = match builder
        .with_tooltip(tooltip(view))
        .with_menu(Box::new(build_menu(view)))
        .build()
    {
        Ok(icon) => icon,
        Err(e) => return note(&trace, "no-icon", &e.to_string()),
    };
    let doorbell = FolderWatch::new(paths.root(), Files::FolderOnly, || {
        DispatchQueue::main().exec_async(refresh);
    });
    TRAY.set(Some(Tray {
        icon,
        paths,
        engine,
        trace,
        busy: None,
        reset_failed: false,
        shown: Some(view),
        _doorbell: doorbell,
    }));
    // Fresh facts as the menu opens: this runs on the main thread before the menu shows.
    TrayIconEvent::set_event_handler(Some(|event| {
        if let TrayIconEvent::Click {
            button_state: MouseButtonState::Down,
            ..
        } = event
        {
            refresh();
        }
    }));
    // After the menu closes, on the main thread.
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(|event: MenuEvent| {
        let id = event.id.0;
        DispatchQueue::main().exec_async(move || act(&id));
    })));
    // NOMO_TEST_SHOW_MENU (screenshots, NOM-337): open the menu once at start and print where the icon is.
    // Half a second in, once AppKit has placed the status item (before that its frame is empty).
    if std::env::var_os("NOMO_TEST_SHOW_MENU").is_some() {
        let _ = DispatchQueue::main().after(dispatch2::DispatchTime::NOW.time(500_000_000), || {
            with_tray(|tray| {
                if let Some(rect) = tray.icon.rect() {
                    nomo::commands::print(&format!(
                        "icon {} {} {} {}",
                        rect.position.x, rect.position.y, rect.size.width, rect.size.height
                    ));
                }
                tray.icon.show_menu();
            });
        });
    }
    app.run();
}

/// Read the facts again; rebuild the menu and icon when they changed.
fn refresh() {
    with_tray(|tray| {
        let view = View {
            facts: menu::read(&tray.paths, Clock::real().now()),
            busy: tray.busy,
            reset_failed: tray.reset_failed,
        };
        if tray.shown == Some(view) {
            return;
        }
        tray.icon.set_menu(Some(Box::new(build_menu(view))));
        // `set_icon_templated` re-sets the template flag with every new image. On a failure the old glyph stays.
        let set = glyph(view.facts.link).and_then(|icon| {
            tray.icon
                .set_icon_templated(Some(icon))
                .map_err(|e| format!("{:?}: {e}", view.facts.link))
        });
        if let Err(why) = set {
            note(&tray.trace, "glyph-failed", &why);
        }
        let _ = tray.icon.set_tooltip(Some(tooltip(view)));
        tray.shown = Some(view);
    });
}

fn with_tray(f: impl FnOnce(&mut Tray)) {
    TRAY.with(|tray| {
        // Never re-entered in practice; skipping beats a panic if AppKit ever calls back mid-update.
        if let Ok(mut tray) = tray.try_borrow_mut()
            && let Some(tray) = tray.as_mut()
        {
            f(tray);
        }
    });
}

fn act(id: &str) {
    if id == "quit" {
        // The icon goes first, on this (main) thread; the helper is never touched (it goes back to idling out).
        TRAY.with(|tray| drop(tray.replace(None)));
        std::process::exit(0);
    }
    with_tray(|tray| {
        let Some(facts) = tray.shown.map(|v| v.facts) else {
            return;
        };
        let paths = &tray.paths;
        let done = match id {
            "usage" => {
                let switch = if facts.usage_on {
                    Switch::Off
                } else {
                    Switch::On
                };
                nomo::commands::usage::apply(paths, switch).map(drop)
            }
            "approvals" => {
                let switch = match facts.approvals {
                    Approvals::On => Switch::Off,
                    Approvals::Paused | Approvals::FreePlan => Switch::On,
                };
                nomo::hold::approvals::apply(paths, switch).map(drop)
            }
            "login" => login_item::set_wanted(paths, !facts.start_at_login).map(|()| {
                // The OS half comes with the Mac app (NOM-341).
                let paired = facts.link != Link::NotPaired;
                login_item::sync(paths, paired, &mut login_item::Unsupported);
            }),
            "help" => run_in_background(Command::new("/usr/bin/open").arg(HELP_URL)),
            "pair" => start(tray, Busy::Pairing, &[&["pair"], &["pair", "wait"]]),
            "unpair" => start(tray, Busy::Unpairing, &[&["unpair"]]),
            "reset" => start(tray, Busy::Resetting, &[&["reset"]]),
            _ => Ok(()),
        };
        if let Err(e) = done {
            note(&tray.trace, id, &e.kind().to_string());
        }
    });
    refresh();
}

/// Run `nomo <steps>` one after another (each only if the one before succeeded), off the main thread, with
/// the menu saying so until they end. A step that fails is traced with its exit code.
fn start(tray: &mut Tray, busy: Busy, steps: &[&[&str]]) -> std::io::Result<()> {
    if tray.busy.is_some() {
        return Ok(());
    }
    let engine = tray.engine.clone();
    let steps: Vec<Vec<String>> = steps
        .iter()
        .map(|s| s.iter().map(|&a| a.to_owned()).collect())
        .collect();
    std::thread::Builder::new()
        .name("nomo-menu-command".to_owned())
        .spawn(move || {
            let mut failed = None;
            for step in steps {
                let why = match quiet(Command::new(&engine).args(&step)).status() {
                    Ok(status) if status.success() => continue,
                    Ok(status) => status
                        .code()
                        .map_or_else(|| "killed".to_owned(), |code| format!("exit {code}")),
                    Err(e) => e.kind().to_string(),
                };
                failed = Some((step.join(" "), why));
                break;
            }
            DispatchQueue::main().exec_async(move || {
                with_tray(|tray| {
                    tray.busy = None;
                    if busy == Busy::Resetting {
                        tray.reset_failed = failed.is_some();
                    }
                    if let Some((step, why)) = &failed {
                        note(&tray.trace, step, why);
                    }
                });
                refresh();
            });
        })?;
    tray.busy = Some(busy);
    Ok(())
}

/// Start `cmd` and reap it from a thread (so it never lingers as a zombie).
fn run_in_background(cmd: &mut Command) -> std::io::Result<()> {
    let mut child = quiet(cmd).spawn()?;
    std::thread::Builder::new()
        .name("nomo-menu-reaper".to_owned())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

fn quiet(cmd: &mut Command) -> &mut Command {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
}

fn build_menu(view: View) -> Menu {
    let View {
        facts,
        busy,
        reset_failed,
    } = view;
    let paired = facts.link != Link::NotPaired;
    let idle = busy.is_none();
    // The coloured dot is text: macOS draws no item images in this menu, and a coloured title would take
    // AppKit's attribute statics, which only `unsafe` code can read.
    let status = match (busy, facts.link) {
        (Some(Busy::Pairing), _) => "🟠 Pairing — scan the QR code in your browser",
        (Some(Busy::Unpairing), _) => "⚪ Unpairing…",
        (Some(Busy::Resetting), _) => "🟠 Resetting…",
        (None, Link::Connected) => "🟢 Connected to your iPhone",
        // Positive copy for a passing state, in amber: never "Failed".
        (None, Link::Reconnecting) => "🟠 Reconnecting…",
        (None, Link::NotPaired) => "⚪ Not paired",
    };
    let status = MenuItem::with_id("status", status, false, None);
    let usage = CheckMenuItem::with_id(
        "usage",
        "Send usage from this computer",
        paired && idle,
        facts.usage_on,
        None,
    );
    let approvals = match facts.approvals {
        Approvals::On => MenuItem::with_id("approvals", "Pause approvals", paired && idle, None),
        Approvals::Paused => {
            MenuItem::with_id("approvals", "Resume approvals", paired && idle, None)
        }
        Approvals::FreePlan => MenuItem::with_id(
            "approvals",
            "Approvals: free plan, prompts stay on this computer",
            false,
            None,
        ),
    };
    let pair = MenuItem::with_id("pair", "Pair with iPhone…", idle, None);
    // Two steps: the submenu, then the item in it.
    let confirm = MenuItem::with_id("unpair", "Unpair this computer", idle, None);
    let unpair = Submenu::new("Unpair", idle);
    let _ = unpair.append(&confirm);
    let reset = MenuItem::with_id("reset", "Reset stuck sessions", idle, None);
    // Held up by another reset, or by this very Nomo Desktop stuck mid-start: a restart lets go of that.
    let reset_failed = (reset_failed && idle).then(|| {
        MenuItem::with_id(
            "reset-failed",
            "Reset didn't run (held up): try again, or quit and reopen Nomo Desktop",
            false,
            None,
        )
    });
    let login = CheckMenuItem::with_id("login", "Start at login", true, facts.start_at_login, None);
    let help = MenuItem::with_id("help", "Help", true, None);
    let quit = MenuItem::with_id("quit", "Quit Nomo Desktop", true, None);
    let sep = || PredefinedMenuItem::separator();
    let (s1, s2, s3, s4) = (sep(), sep(), sep(), sep());
    let link_item: &dyn IsMenuItem = if paired { &unpair } else { &pair };
    let mut items: Vec<&dyn IsMenuItem> = vec![
        &status, &s1, &usage, &approvals, &s2, link_item, &reset, &s3, &login, &help, &s4, &quit,
    ];
    if let Some(failed) = &reset_failed {
        items.insert(7, failed);
    }
    let menu = Menu::new();
    for item in items {
        // A muda append fails only for an item already in another menu, which these never are.
        let _ = menu.append(item);
    }
    menu
}

fn tooltip(view: View) -> &'static str {
    match view.facts.link {
        Link::Connected => "Nomo Desktop: connected",
        Link::Reconnecting => "Nomo Desktop: reconnecting",
        Link::NotPaired => "Nomo Desktop: not paired",
    }
}

// ---- the glyph: the approved template PNGs in ./glyphs (its README says how to regenerate them) ---------------

/// The menu bar glyph for a link state: 32 px drawn at 16 pt (2x), black on clear (a template: macOS tints
/// it). Decoded only when the state changes, never per frame. The error names the glyph and why.
fn glyph(link: Link) -> Result<tray_icon::Icon, String> {
    let (rgba, width, height) = decode(glyph_png(link)).map_err(|e| format!("{link:?}: {e}"))?;
    tray_icon::Icon::from_rgba_with_scale(rgba, width, height, 2.0)
        .map_err(|e| format!("{link:?}: {e}"))
}

/// Connected: the app icon's three arcs and the blob, eyes open. Otherwise: no arcs, a "zZ", eyes "- -".
fn glyph_png(link: Link) -> &'static [u8] {
    match link {
        Link::Connected => include_bytes!("glyphs/menubar-connected@2x.png"),
        Link::Reconnecting | Link::NotPaired => {
            include_bytes!("glyphs/menubar-disconnected@2x.png")
        }
    }
}

/// An 8-bit RGBA PNG's pixels and size; an error for any other PNG (the assets are 8-bit RGBA, tested below).
fn decode(png: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .map_err(|e| e.to_string())?;
    let size = reader.output_buffer_size().ok_or("image too large")?;
    let mut rgba = vec![0; size];
    let frame = reader.next_frame(&mut rgba).map_err(|e| e.to_string())?;
    if (frame.color_type, frame.bit_depth) != (png::ColorType::Rgba, png::BitDepth::Eight) {
        return Err(format!(
            "{:?} {:?}, not 8-bit RGBA",
            frame.color_type, frame.bit_depth
        ));
    }
    rgba.truncate(frame.buffer_size());
    Ok((rgba, frame.width, frame.height))
}

/// `{event:"desktop-menu",result,why}`: an action that did not go through.
fn note(trace: &TraceFile, result: &str, why: &str) {
    #[derive(Serialize)]
    struct Line<'a> {
        event: &'static str,
        result: &'a str,
        why: &'a str,
    }
    trace.write(
        Clock::real().now(),
        &Line {
            event: "desktop-menu",
            result,
            why,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_state_gets_its_glyph() {
        let connected: &[u8] = include_bytes!("glyphs/menubar-connected@2x.png");
        let asleep: &[u8] = include_bytes!("glyphs/menubar-disconnected@2x.png");
        assert_eq!(glyph_png(Link::Connected), connected);
        assert_eq!(glyph_png(Link::Reconnecting), asleep);
        assert_eq!(glyph_png(Link::NotPaired), asleep);
        assert_ne!(connected, asleep);
        assert_ne!(
            decode(connected).unwrap().0,
            decode(asleep).unwrap().0,
            "the two glyphs draw different pixels"
        );
        for link in [Link::Connected, Link::Reconnecting, Link::NotPaired] {
            assert!(glyph(link).is_ok(), "{link:?}");
        }
    }

    /// 32 px (16 pt at 2x) and a pure template: every pixel black, only alpha varies, and not blank.
    #[test]
    fn glyphs_are_32_px_templates() {
        for link in [Link::Connected, Link::NotPaired] {
            let (rgba, width, height) = decode(glyph_png(link)).unwrap();
            assert_eq!(
                (width, height, rgba.len()),
                (32, 32, 32 * 32 * 4),
                "{link:?}"
            );
            let (pixels, _) = rgba.as_chunks::<4>();
            assert!(
                pixels.iter().all(|&[r, g, b, _]| [r, g, b] == [0, 0, 0]),
                "{link:?}"
            );
            assert!(pixels.iter().any(|&[.., a]| a == 255), "{link:?}");
            assert!(pixels.iter().any(|&[.., a]| a == 0), "{link:?}");
        }
    }
}
