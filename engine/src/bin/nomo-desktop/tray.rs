//! The menu bar icon (macOS, NOM-337) and the tray icon (Windows, NOM-339), and their one menu: this file is the
//! same code on both, and every menu action here runs on both. Only what the OS decides lives in `tray/mac.rs`
//! and `tray/windows.rs`: the run loop that owns the main thread, the hop back onto it, and the glyph.
//!
//! Everything here lives on the main thread: the icon is made there, every menu action is sent back there
//! ([`os::on_main`]), and Quit drops the icon there before the process ends. The menu text is English only,
//! and every action is also a `nomo` command, so nothing here is the only way to do anything.
//!
//! The menu is rebuilt from [`menu::read`] when it opens (only when the facts changed) and after each action
//! (always: muda flips a check item's tick on click, and an action that failed changes no fact), and the glyph
//! whenever the state folder changes (its doorbell). No timer: between those, nothing runs.

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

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
use tray_icon::{Icon, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[cfg(target_os = "macos")]
#[path = "tray/mac.rs"]
mod os;
#[cfg(windows)]
#[path = "tray/windows.rs"]
mod os;

#[cfg(windows)]
pub use os::quit_soon;

const HELP_URL: &str = "https://docs.nomo.gg/sessions/troubleshooting";

/// How long an icon with a GUID that the shell has not taken waits for the taskbar (at sign-in the Run key can
/// start Nomo Desktop before it exists) before it goes without its GUID.
const TASKBAR_GRACE: Duration = Duration::from_secs(45);

struct Tray {
    icon: TrayIcon,
    paths: StatePaths,
    engine: PathBuf,
    trace: TraceFile,
    /// The companion's own view of its login item: the Run key on Windows, `SMAppService` on macOS.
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

/// Why a refresh runs; [`rebuild_menu`] says what it rebuilds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refresh {
    /// The state folder changed: the glyph and the tooltip, plus the menu where it is safe to replace while it
    /// is open ([`os::REBUILD_MENU_ON_RING`]).
    Ring,
    /// The menu is about to open.
    Opening,
    /// An action just ran (the menu is closed).
    Acted,
}

/// Replace the menu now? `changed`: its facts differ from what it shows.
fn rebuild_menu(what: Refresh, changed: bool) -> bool {
    match what {
        // muda has already flipped the clicked item's tick; an action that failed (or was refused) changes no
        // fact, and only a rebuild puts the tick back.
        Refresh::Acted => true,
        Refresh::Opening => changed,
        Refresh::Ring => changed && os::REBUILD_MENU_ON_RING,
    }
}

/// What to do about an icon the shell did not take ([`os::shown`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unshown {
    /// Drop it and make it again (dropping deletes it by its GUID, which may clear a dead owner's entry).
    TryAgain,
    /// Keep it: tray-icon adds it again, GUID and all, when the taskbar appears (`TaskbarCreated`). Check once
    /// more after [`TASKBAR_GRACE`].
    WaitForTaskbar,
    /// Still not shown after the wait: make it without the GUID, so the user at least gets an icon (its
    /// taskbar setting then does not follow it).
    FallBack,
    /// Nothing else to try (no GUID): tray-icon adds it when the taskbar appears.
    Keep,
}

/// `check`: 0 and 1 at start, 2 after [`TASKBAR_GRACE`]; `guid`: the icon carries one.
fn unshown(check: u8, guid: bool) -> Unshown {
    match (check, guid) {
        (0, _) => Unshown::TryAgain,
        (1, true) => Unshown::WaitForTaskbar,
        (_, true) => Unshown::FallBack,
        (_, false) => Unshown::Keep,
    }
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
    let login = os::login_item(&paths);
    let view = View {
        facts: menu::read(&paths, Clock::real().now(), login.as_ref()),
        busy: None,
        reset_failed: false,
    };
    let Some((icon, waiting)) = show_icon(&paths, view, &trace) else {
        return;
    };
    // From here a quit from another thread goes through this thread's loop, which takes the icon down first.
    #[cfg(windows)]
    os::icon_up();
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
    // One check, once, through this thread's loop (a quit before it ends the process, thread and all).
    if waiting {
        let _ = std::thread::Builder::new()
            .name("nomo-tray-recheck".to_owned())
            .spawn(|| {
                std::thread::sleep(TASKBAR_GRACE);
                os::on_main(recheck);
            });
    }
    // Fresh facts as the menu opens: this runs on the main thread before the menu shows (the press comes
    // before the release that opens it).
    TrayIconEvent::set_event_handler(Some(|event| {
        if let TrayIconEvent::Click {
            button_state: MouseButtonState::Down,
            ..
        } = event
        {
            refresh(Refresh::Opening);
        }
    }));
    // After the menu closes, on the main thread.
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(|event: MenuEvent| {
        let id = event.id.0;
        os::on_main(move || act(&id));
    })));
    platform.run();
}

/// Make the icon and check that the shell shows it. Windows can drop an icon and still report success
/// (tray-icon 0.28 ignores a failed `NIM_ADD`: no taskbar yet at sign-in, or the GUID's entry left behind by
/// an unclean exit): [`os::shown`] asks the shell, and [`unshown`] says what follows. Each refusal is a
/// `no-icon` trace line. True with the icon: it waits for the taskbar ([`recheck`]). On macOS one build.
fn show_icon(paths: &StatePaths, view: View, trace: &TraceFile) -> Option<(TrayIcon, bool)> {
    // Without a glyph the icon still shows (empty) and its menu still works; the trace says why.
    let glyph = match os::glyph(paths, view.facts.link) {
        Ok(glyph) => Some(glyph),
        Err(why) => {
            note(trace, "glyph-failed", &why);
            None
        }
    };
    let guid = os::guid();
    for check in 0.. {
        let icon = match build_icon(guid, glyph.as_ref(), view) {
            Ok(icon) => icon,
            Err(e) => {
                note(trace, "no-icon", &e.to_string());
                return None;
            }
        };
        let Err(why) = os::shown(&icon, glyph.clone()) else {
            return Some((icon, false));
        };
        let (then, kept) = match unshown(check, guid.is_some()) {
            Unshown::TryAgain => ("trying again", None),
            Unshown::WaitForTaskbar => ("kept GUID, waiting for the taskbar", Some(true)),
            Unshown::Keep | Unshown::FallBack => ("kept, waiting for the taskbar", Some(false)),
        };
        note(trace, "no-icon", &format!("not shown ({why}), {then}"));
        if let Some(waiting) = kept {
            return Some((icon, waiting));
        }
        // Dropped before the next one is added: `NIM_DELETE` first.
        drop(icon);
    }
    None
}

/// The one check [`TASKBAR_GRACE`] after a start the shell did not take: shown by now (the taskbar came), or
/// made again without the GUID.
fn recheck() {
    with_tray(|tray| {
        let glyph = os::glyph(&tray.paths, tray.shown_link).ok();
        let Err(why) = os::shown(&tray.icon, glyph.clone()) else {
            return note(&tray.trace, "shown-late", "the taskbar took it");
        };
        if unshown(2, os::guid().is_some()) != Unshown::FallBack {
            return;
        }
        match build_icon(None, glyph.as_ref(), tray.shown) {
            Ok(icon) => {
                // The GUID icon goes as this one takes its place.
                tray.icon = icon;
                note(
                    &tray.trace,
                    "no-icon",
                    &format!("still not shown ({why}), fell back without GUID"),
                );
            }
            Err(e) => note(
                &tray.trace,
                "no-icon",
                &format!("fall back without GUID: {e}"),
            ),
        }
    });
}

/// One icon for `view`, with `guid` when given. `Icon` is a shared handle: a clone is the same loaded image.
fn build_icon(guid: Option<u128>, glyph: Option<&Icon>, view: View) -> tray_icon::Result<TrayIcon> {
    let mut builder = TrayIconBuilder::new();
    if let Some(guid) = guid {
        builder = builder.with_guid(guid);
    }
    if let Some(glyph) = glyph {
        builder = os::with_glyph(builder, glyph.clone());
    }
    builder
        .with_tooltip(tooltip(view.facts.link))
        .with_menu(Box::new(build_menu(view)))
        .build()
}

/// Read the facts again; rebuild the glyph, the tooltip and (per [`rebuild_menu`]) the menu.
fn refresh(what: Refresh) {
    with_tray(|tray| {
        let now = Clock::real().now();
        let link = if what == Refresh::Ring && !os::REBUILD_MENU_ON_RING {
            // Only the glyph follows a ring here: only the link is read (no registry, no menu facts).
            menu::link(&tray.paths, now)
        } else {
            // A ring keeps the login fact the menu shows (macOS rebuilds on rings: no login items XPC call at
            // every state-folder change); opening the menu and an action read it again.
            let login = if what == Refresh::Ring {
                tray.shown.facts.login
            } else {
                menu::login_now(&tray.paths, tray.login.as_ref())
            };
            let view = View {
                facts: menu::read_with_login(&tray.paths, now, login),
                busy: tray.busy,
                reset_failed: tray.reset_failed,
            };
            if rebuild_menu(what, tray.shown != view) {
                tray.icon.set_menu(Some(Box::new(build_menu(view))));
                tray.shown = view;
            }
            view.facts.link
        };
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
        if os::TOOLTIP_FOLLOWS_LINK {
            let _ = tray.icon.set_tooltip(Some(tooltip(link)));
        }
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
            // Never offered while turned off in the OS, or with nothing to switch ([`menu::entries`]).
            "login" if matches!(facts.login, Login::On | Login::Off) => {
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
    refresh(Refresh::Acted);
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

/// The tooltip: the link state where it can follow it ([`os::TOOLTIP_FOLLOWS_LINK`]), else the name.
fn tooltip(link: Link) -> &'static str {
    if !os::TOOLTIP_FOLLOWS_LINK {
        return "Nomo Desktop";
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// After an action the menu is always rebuilt (a failed click's tick goes back); as it opens only on a
    /// change; on a ring only where an open menu may be replaced.
    #[test]
    fn the_menu_is_rebuilt_after_every_action() {
        for changed in [false, true] {
            assert!(rebuild_menu(Refresh::Acted, changed), "{changed}");
            assert_eq!(rebuild_menu(Refresh::Opening, changed), changed);
            assert_eq!(
                rebuild_menu(Refresh::Ring, changed),
                changed && os::REBUILD_MENU_ON_RING
            );
        }
    }

    /// An icon the shell did not take: once more, then kept with its GUID for the taskbar (sign-in), and only
    /// after the wait without it. Without a GUID there is nothing else to try.
    #[test]
    fn an_icon_waits_for_the_taskbar_before_it_drops_its_guid() {
        assert_eq!(unshown(0, true), Unshown::TryAgain);
        assert_eq!(unshown(1, true), Unshown::WaitForTaskbar);
        assert_eq!(unshown(2, true), Unshown::FallBack);
        assert_eq!(unshown(0, false), Unshown::TryAgain);
        assert_eq!(unshown(1, false), Unshown::Keep);
        assert_eq!(unshown(2, false), Unshown::Keep);
    }
}
