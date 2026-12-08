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
}

struct Tray {
    icon: TrayIcon,
    paths: StatePaths,
    engine: PathBuf,
    trace: TraceFile,
    busy: Option<Busy>,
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
    let view = View { facts, busy: None };
    let mut builder = TrayIconBuilder::new();
    if let Some(glyph) = glyph(facts.link == Link::Connected) {
        builder = builder.with_icon_templated(glyph);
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
        };
        if tray.shown == Some(view) {
            return;
        }
        tray.icon.set_menu(Some(Box::new(build_menu(view))));
        let _ = tray
            .icon
            .set_icon_templated(glyph(view.facts.link == Link::Connected));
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
/// the menu saying so until they end.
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
            for step in steps {
                let ok = quiet(Command::new(&engine).args(&step))
                    .status()
                    .is_ok_and(|s| s.success());
                if !ok {
                    break;
                }
            }
            DispatchQueue::main().exec_async(|| {
                with_tray(|tray| tray.busy = None);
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
    let View { facts, busy } = view;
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
    let login = CheckMenuItem::with_id("login", "Start at login", true, facts.start_at_login, None);
    let help = MenuItem::with_id("help", "Help", true, None);
    let quit = MenuItem::with_id("quit", "Quit Nomo Desktop", true, None);
    let sep = || PredefinedMenuItem::separator();
    let (s1, s2, s3, s4) = (sep(), sep(), sep(), sep());
    let link_item: &dyn IsMenuItem = if paired { &unpair } else { &pair };
    let items: [&dyn IsMenuItem; 12] = [
        &status, &s1, &usage, &approvals, &s2, link_item, &reset, &s3, &login, &help, &s4, &quit,
    ];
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

// ---- the drawn glyph: no image file, no image decoder ---------------------------------------------------------

/// The menu bar glyph, 36 px (18 pt at 2x), black on clear (a template: macOS tints it). A bot head: filled
/// with two eyes cut out when connected, an outline otherwise.
fn glyph(connected: bool) -> Option<tray_icon::Icon> {
    const SIZE: u16 = 36;
    let rgba = paint(SIZE, |x, y| {
        let head = rounded_rect(x - 18.0, y - 18.5, 13.0, 11.0, 6.0);
        let eyes = circle(x - 12.5, y - 18.5, 2.6).min(circle(x - 23.5, y - 18.5, 2.6));
        let d = if connected {
            head.max(-eyes)
        } else {
            (head.abs() - 1.4).min(eyes)
        };
        ([0, 0, 0], coverage(d))
    });
    tray_icon::Icon::from_rgba(rgba, SIZE.into(), SIZE.into()).ok()
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "coverage is clamped to 0..=1, so the rounded alpha is always in 0..=255"
)]
fn paint(size: u16, pixel: impl Fn(f32, f32) -> ([u8; 3], f32)) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(usize::from(size) * usize::from(size) * 4);
    for y in 0..size {
        for x in 0..size {
            let ([r, g, b], a) = pixel(f32::from(x) + 0.5, f32::from(y) + 0.5);
            rgba.extend_from_slice(&[r, g, b, (a * 255.0).round() as u8]);
        }
    }
    rgba
}

/// Antialiased coverage of a signed distance (negative inside).
fn coverage(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

fn circle(dx: f32, dy: f32, r: f32) -> f32 {
    dx.hypot(dy) - r
}

fn rounded_rect(dx: f32, dy: f32, half_w: f32, half_h: f32, r: f32) -> f32 {
    let (qx, qy) = (dx.abs() - half_w + r, dy.abs() - half_h + r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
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
