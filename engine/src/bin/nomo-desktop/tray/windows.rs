//! The tray icon's Windows side (NOM-339): the Win32 message loop on the main thread (`winmsg_executor`, which
//! keeps the FFI inside itself), a channel into that loop for the hop back onto it, and the approved colour
//! glyphs (`glyphs/tray-*.ico`).
//!
//! Windows 11 puts a new icon in the hidden-icons overflow and offers no supported way to promote it; Nomo
//! never writes the undocumented `IsPromoted` value. The pairing page and the docs say how to show it.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use nomo::base::fsx;
use nomo::base::paths::StatePaths;
use nomo::desktop::ids;
use nomo::desktop::login_item::{LoginItemOs, Unsupported};
use nomo::desktop::menu::Link;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::run_key::RunKey;

#[path = "windows_balloon.rs"]
mod balloon;

/// Windows destroys a menu that is replaced while it is open (muda frees its `HMENU`), and a ring can arrive
/// while it is: only the glyph follows a ring; the menu is rebuilt as it opens and after an action.
pub const REBUILD_MENU_ON_RING: bool = false;

/// tray-icon 0.28's `set_tooltip` leaves out the icon's GUID, and the shell refuses a call on a GUID icon without
/// it (`NOTIFYICONDATAW` docs, Troubleshooting 1): the tooltip stays the name; the glyph says the state.
pub const TOOLTIP_FOLLOWS_LINK: bool = false;

/// Help: how to find the icon among the hidden icons and keep it by the clock.
pub const HELP_PAGE: &str = "https://docs.nomo.gg/setup/windows#cant-see-icon";

type Job = Box<dyn FnOnce() + Send>;

/// The way into the main thread's loop, from any thread.
static MAIN: OnceLock<UnboundedSender<Job>> = OnceLock::new();
/// The icon is up and the loop runs (or is about to): a job sent now will run, and a quit must take the icon
/// down first.
static ICON_UP: AtomicBool = AtomicBool::new(false);

/// The loop's end of the channel.
pub struct Platform {
    jobs: UnboundedReceiver<Job>,
}

impl Platform {
    pub fn start() -> Result<Self, &'static str> {
        let (send, jobs) = unbounded_channel();
        MAIN.set(send).map_err(|_| "started-twice")?;
        Ok(Platform { jobs })
    }

    /// The Win32 message loop, until Quit: it dispatches the icon's and the menu's window messages, and runs
    /// each job sent here in between. Blocked in `GetMessage` while nothing happens (no timer).
    pub fn run(mut self) {
        winmsg_executor::block_on(async move {
            // `MAIN` keeps a sender for the process's life, so this waits forever between jobs.
            while let Some(job) = self.jobs.recv().await {
                job();
            }
        });
    }
}

/// Run `job` on the main thread, in its loop (jobs sent before the loop starts wait for it).
pub fn on_main(job: impl FnOnce() + Send + 'static) {
    if let Some(main) = MAIN.get() {
        let _ = main.send(Box::new(job));
    }
}

/// The icon exists: from now on [`quit_soon`] goes through the loop (set right after it is made, before the loop
/// starts; a quit sent in between waits in the channel for it).
pub fn icon_up() {
    ICON_UP.store(true, Ordering::SeqCst);
}

/// Quit from any thread (a newer Nomo Desktop's `companion.stop`): the icon goes on its own thread first, then
/// the process. With no icon the process just ends.
pub fn quit_soon() {
    if ICON_UP.load(Ordering::SeqCst) {
        on_main(|| super::quit());
    } else {
        std::process::exit(0);
    }
}

/// The Run key, when this is the installed companion; otherwise nothing to switch.
pub fn login_item(_paths: &StatePaths) -> Box<dyn LoginItemOs> {
    match RunKey::installed() {
        Some(key) => Box::new(key),
        None => Box::new(Unsupported),
    }
}

/// The installed companion's icon carries its GUID, so the user's choice to show it on the taskbar survives
/// updates. Windows ties a GUID to the exe's path: a copy anywhere else goes without.
pub fn guid() -> Option<u128> {
    RunKey::installed().map(|_| ids::WINDOWS_TRAY_GUID)
}

/// Is the icon in the notification area? tray-icon returns Ok from `build` even when the shell refused the add,
/// so this asks the shell: `NIM_MODIFY` (here `set_icon`, which carries the GUID) fails for an icon it does not
/// have. Re-setting the same glyph changes nothing on screen. (`rect()` is no test: `Shell_NotifyIconGetRect`
/// documents nothing for an icon in the hidden-icons overflow.)
pub fn shown(icon: &TrayIcon, glyph: Option<Icon>) -> Result<(), String> {
    icon.set_icon(glyph).map_err(|e| e.to_string())
}

pub fn with_glyph(builder: TrayIconBuilder, glyph: Icon) -> TrayIconBuilder {
    builder.with_icon(glyph)
}

pub fn set_glyph(icon: &TrayIcon, glyph: Icon) -> tray_icon::Result<()> {
    icon.set_icon(Some(glyph))
}

/// The first-launch bubble (NOM-398) once the icon is up: now, through the loop (the shell has taken the icon, or
/// it waits for the taskbar and refuses the balloon, which then comes at a later start).
pub fn when_placed(job: impl FnOnce() + Send + 'static) {
    on_main(job);
}

/// The first-launch bubble: a balloon on the icon ([`balloon::show`]), its first line the title.
pub fn show_bubble(icon: &TrayIcon, [title, text]: [&str; 2]) -> Result<(), &'static str> {
    let guid = guid().ok_or("no-guid")?;
    if balloon::show(icon.window_handle(), guid, title, text) {
        Ok(())
    } else {
        Err("refused")
    }
}

/// Windows hides the balloon itself.
pub fn close_bubble() {}

// ---- the glyph: the approved colour .ico files in ../glyphs (gen.py builds them) --------------------------------

/// The tray glyph for a link state, in colour with a glass finish (it suits light and dark taskbars). Loaded
/// from its file in the state folder, written from the copy built in when missing or different: Windows picks
/// the frame for the screen's scaling (16 px at 100% up to 64 px at 400%) only when it loads an icon from a
/// file. Only when the state changes. The error names the glyph and why.
pub fn glyph(paths: &StatePaths, link: Link) -> Result<Icon, String> {
    let (state, bytes) = glyph_ico(link);
    let file = paths.tray_glyph(state);
    if !holds(&file, bytes) {
        fsx::atomic_write(&file, bytes, Some(fsx::MODE_OWNER_ONLY))
            .map_err(|e| format!("{link:?}: {e}"))?;
    }
    Icon::from_path(&file, None).map_err(|e| format!("{link:?}: {e}"))
}

/// Connected: the app icon's three arcs and the blob, eyes open. Otherwise: no arcs, a "zZ", eyes "- -".
fn glyph_ico(link: Link) -> (&'static str, &'static [u8]) {
    match link {
        Link::Connected => ("connected", include_bytes!("../glyphs/tray-connected.ico")),
        Link::Reconnecting | Link::NotPaired => (
            "disconnected",
            include_bytes!("../glyphs/tray-disconnected.ico"),
        ),
    }
}

/// `file` holds exactly `bytes` (its size first, so a big stranger is never read).
fn holds(file: &std::path::Path, bytes: &[u8]) -> bool {
    std::fs::metadata(file).is_ok_and(|m| u64::try_from(bytes.len()).is_ok_and(|n| n == m.len()))
        && std::fs::read(file).is_ok_and(|on_disk| on_disk == bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each state's .ico: a real icon file of the seven sizes gen.py packs, and the two differ.
    #[test]
    fn each_state_gets_its_glyph() {
        let (connected, asleep) = (glyph_ico(Link::Connected), glyph_ico(Link::NotPaired));
        assert_eq!(glyph_ico(Link::Reconnecting), asleep);
        assert_ne!(connected.1, asleep.1);
        for (_, ico) in [connected, asleep] {
            // ICONDIR: reserved 0, type 1 (icon), 7 images; then each entry's width.
            assert_eq!(ico.get(..6), Some([0, 0, 1, 0, 7, 0].as_slice()));
            let sizes: Vec<u8> = (0..7)
                .filter_map(|i| ico.get(6 + 16 * i).copied())
                .collect();
            assert_eq!(sizes, [16, 20, 24, 32, 40, 48, 64]);
        }
    }

    /// Written once, loaded by Windows, and left alone while it holds the right bytes.
    #[test]
    fn the_glyph_file_is_written_once_and_loads() {
        let dir = std::env::temp_dir().join(format!("nomo-tray-glyph-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = StatePaths::at(&dir);
        for link in [Link::Connected, Link::NotPaired] {
            assert!(glyph(&paths, link).is_ok(), "{link:?}");
        }
        let file = paths.tray_glyph("connected");
        assert!(holds(&file, glyph_ico(Link::Connected).1));
        let written = std::fs::metadata(&file).and_then(|m| m.modified()).unwrap();
        assert!(glyph(&paths, Link::Connected).is_ok());
        assert_eq!(
            std::fs::metadata(&file).and_then(|m| m.modified()).unwrap(),
            written,
            "not written again"
        );
        std::fs::write(&file, b"stranger").unwrap();
        assert!(glyph(&paths, Link::Connected).is_ok(), "put right");
        assert!(holds(&file, glyph_ico(Link::Connected).1));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
