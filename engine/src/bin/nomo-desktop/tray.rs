//! The menu bar icon (macOS, NOM-337) and the tray icon (Windows, NOM-339), and their one menu: this file is the
//! same code on both, and every menu action here runs on both. Only what the OS decides lives in `tray/mac.rs`
//! and `tray/windows.rs`: the run loop that owns the main thread, the hop back onto it, and the glyph.
//!
//! Everything here lives on the main thread: the icon is made there, every menu action is sent back there
//! ([`os::on_main`]), and Quit drops the icon there before the process ends. The menu text is English only,
//! and every action is also a `nomo` command, so nothing here is the only way to do anything.
//!
//! The menu is rebuilt from [`menu::read`] when it opens and after each action, and the glyph whenever the state
//! folder changes (its doorbell), each only when the facts changed. No timer: between those, nothing runs.

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::Command;

use nomo::base::clock::Clock;
use nomo::base::paths::StatePaths;
use nomo::base::trace::TraceFile;
use nomo::base::watch::{Files, FolderWatch};
use nomo::desktop::login_item::LoginItemOs;
use nomo::desktop::menu::{self, Approvals, Busy, Entry, Link, Login, View};
use nomo::helper::ownership::detached_command;
use nomo::hold::approvals::Switch;
use serde::Serialize;
use tray_icon::menu::{
    CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[cfg(target_os = "macos")]
#[path = "tray/mac.rs"]
mod os;
#[cfg(windows)]
#[path = "tray/windows.rs"]
mod os;

#[cfg(windows)]
pub use os::quit_soon;

const HELP_URL: &str = "https://docs.nomo.gg/sessions/troubleshooting";

struct Tray {
    icon: TrayIcon,
    paths: StatePaths,
    engine: PathBuf,
    trace: TraceFile,
    /// The companion's own view of its login item: the Run key on Windows, none yet on macOS (NOM-341).
    login: Box<dyn LoginItemOs>,
    busy: Option<Busy>,
    reset_failed: bool,
    /// What the menu shows now; its facts are what a click acts on.
    shown: View,
    /// The glyph and tooltip's state now.
    shown_link: Link,
    /// Rings [`refresh`] when the state folder changes; lives as long as the icon.
    _doorbell: Option<FolderWatch>,
}

/// What a refresh rebuilds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refresh {
    /// The glyph and the tooltip, plus the menu where it is safe to replace while it is open
    /// ([`os::REBUILD_MENU_ON_RING`]).
    Ring,
    /// Everything: the menu is closed (about to open, or an action just ran).
    All,
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

/// Show the icon and run the main thread's loop until Quit. Returns only when it cannot start (no main thread,
/// no icon), so the caller can go on keeping the helper running without one.
pub fn run(paths: StatePaths, engine: PathBuf) {
    let trace = TraceFile::new(paths.session_trace());
    let platform = match os::Platform::start() {
        Ok(platform) => platform,
        Err(why) => return note(&trace, "no-icon", why),
    };
    let login = os::login_item();
    let view = View {
        facts: menu::read(&paths, Clock::real().now(), login.as_ref()),
        busy: None,
        reset_failed: false,
    };
    let mut builder = os::identify(TrayIconBuilder::new());
    // Without a glyph the icon still shows (empty) and its menu still works; the trace says why.
    match os::glyph(&paths, view.facts.link) {
        Ok(glyph) => builder = os::with_glyph(builder, glyph),
        Err(why) => note(&trace, "glyph-failed", &why),
    }
    let icon = match builder
        .with_tooltip(tooltip(view.facts.link))
        .with_menu(Box::new(build_menu(view)))
        .build()
    {
        Ok(icon) => icon,
        Err(e) => return note(&trace, "no-icon", &e.to_string()),
    };
    let doorbell = FolderWatch::new(paths.root(), Files::FolderOnly, || {
        os::on_main(|| refresh(Refresh::Ring));
    });
    TRAY.set(Some(Tray {
        icon,
        paths,
        engine,
        trace,
        login,
        busy: None,
        reset_failed: false,
        shown: view,
        shown_link: view.facts.link,
        _doorbell: doorbell,
    }));
    // Fresh facts as the menu opens: this runs on the main thread before the menu shows (the press comes
    // before the release that opens it).
    TrayIconEvent::set_event_handler(Some(|event| {
        if let TrayIconEvent::Click {
            button_state: MouseButtonState::Down,
            ..
        } = event
        {
            refresh(Refresh::All);
        }
    }));
    // After the menu closes, on the main thread.
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(|event: MenuEvent| {
        let id = event.id.0;
        os::on_main(move || act(&id));
    })));
    platform.run();
}

/// Read the facts again; rebuild the glyph, the tooltip and (per `what`) the menu when they changed.
fn refresh(what: Refresh) {
    with_tray(|tray| {
        let view = View {
            facts: menu::read(&tray.paths, Clock::real().now(), tray.login.as_ref()),
            busy: tray.busy,
            reset_failed: tray.reset_failed,
        };
        if (what == Refresh::All || os::REBUILD_MENU_ON_RING) && tray.shown != view {
            tray.icon.set_menu(Some(Box::new(build_menu(view))));
            tray.shown = view;
        }
        let link = view.facts.link;
        if tray.shown_link == link {
            return;
        }
        // On a failure the old glyph stays.
        let set = os::glyph(&tray.paths, link).and_then(|glyph| {
            os::set_glyph(&tray.icon, glyph).map_err(|e| format!("{link:?}: {e}"))
        });
        if let Err(why) = set {
            note(&tray.trace, "glyph-failed", &why);
        }
        let _ = tray.icon.set_tooltip(Some(tooltip(link)));
        tray.shown_link = link;
    });
}

fn with_tray(f: impl FnOnce(&mut Tray)) {
    TRAY.with(|tray| {
        // Never re-entered in practice; skipping beats a panic if the OS ever calls back mid-update.
        if let Ok(mut tray) = tray.try_borrow_mut()
            && let Some(tray) = tray.as_mut()
        {
            f(tray);
        }
    });
}

/// Take the icon down, on this (main) thread, and end the process. The helper is never touched: it goes back
/// to idling out.
fn quit() -> ! {
    TRAY.with(|tray| drop(tray.replace(None)));
    std::process::exit(0);
}

fn act(id: &str) {
    if id == "quit" {
        quit();
    }
    let mut stop = false;
    with_tray(|tray| {
        let facts = tray.shown.facts;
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
            // Never offered while turned off in the OS ([`menu::entries`]).
            "login" if facts.login != Login::TurnedOffInOs => {
                let paired = facts.link != Link::NotPaired;
                let on = facts.login == Login::Off;
                menu::set_login(paths, on, paired, tray.login.as_mut()).map(|quit| stop = quit)
            }
            "help" => nomo::commands::pair::browser_program().map_or(Ok(()), |browser| {
                run_in_background(detached_command(&browser, &[HELP_URL]))
            }),
            "pair" => start(tray, Busy::Pairing, &[&["pair"], &["pair", "wait"]]),
            "unpair" => start(tray, Busy::Unpairing, &[&["unpair"]]),
            "reset" => start(tray, Busy::Resetting, &[&["reset"]]),
            _ => Ok(()),
        };
        if let Err(e) = done {
            note(&tray.trace, id, &e.kind().to_string());
        }
    });
    if stop {
        quit();
    }
    refresh(Refresh::All);
}

/// Run `nomo <steps>` one after another (each only if the one before succeeded), off the main thread, with
/// the menu saying so until they end. A step that fails is traced with its exit code. Each runs as the helper
/// does (`detached_command`: no console window on Windows, `CREATE_NO_WINDOW`).
fn start(tray: &mut Tray, busy: Busy, steps: &[&[&'static str]]) -> std::io::Result<()> {
    if tray.busy.is_some() {
        return Ok(());
    }
    let engine = tray.engine.clone();
    let steps: Vec<Vec<&'static str>> = steps.iter().map(|s| s.to_vec()).collect();
    std::thread::Builder::new()
        .name("nomo-menu-command".to_owned())
        .spawn(move || {
            let mut failed = None;
            for step in steps {
                let why = match detached_command(&engine, &step).status() {
                    Ok(status) if status.success() => continue,
                    Ok(status) => status
                        .code()
                        .map_or_else(|| "killed".to_owned(), |code| format!("exit {code}")),
                    Err(e) => e.kind().to_string(),
                };
                failed = Some((step.join(" "), why));
                break;
            }
            os::on_main(move || {
                with_tray(|tray| {
                    tray.busy = None;
                    if busy == Busy::Resetting {
                        tray.reset_failed = failed.is_some();
                    }
                    if let Some((step, why)) = &failed {
                        note(&tray.trace, step, why);
                    }
                });
                refresh(Refresh::Ring);
            });
        })?;
    tray.busy = Some(busy);
    Ok(())
}

/// Start `cmd` and reap it from a thread (so it never lingers as a zombie).
fn run_in_background(mut cmd: Command) -> std::io::Result<()> {
    let mut child = cmd.spawn()?;
    std::thread::Builder::new()
        .name("nomo-menu-reaper".to_owned())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

/// The native menu for `view`: [`menu::entries`], item for item.
fn build_menu(view: View) -> Menu {
    let menu = Menu::new();
    for entry in menu::entries(view) {
        let item: Box<dyn IsMenuItem> = match entry {
            Entry::Separator => Box::new(PredefinedMenuItem::separator()),
            Entry::Item(item) => native(item),
            Entry::Submenu {
                text,
                enabled,
                item,
            } => {
                let submenu = Submenu::new(text, enabled);
                // A muda append fails only for an item already in another menu, which these never are.
                let _ = submenu.append(native(item).as_ref());
                Box::new(submenu)
            }
        };
        let _ = menu.append(item.as_ref());
    }
    menu
}

fn native(item: menu::Item) -> Box<dyn IsMenuItem> {
    match item.checked {
        Some(checked) => Box::new(CheckMenuItem::with_id(
            item.id,
            item.text,
            item.enabled,
            checked,
            None,
        )),
        None => Box::new(MenuItem::with_id(item.id, item.text, item.enabled, None)),
    }
}

fn tooltip(link: Link) -> &'static str {
    match link {
        Link::Connected => "Nomo Desktop: connected",
        Link::Reconnecting => "Nomo Desktop: reconnecting",
        Link::NotPaired => "Nomo Desktop: not paired",
    }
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
