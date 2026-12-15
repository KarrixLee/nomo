//! The menu bar icon's macOS side (NOM-337): `AppKit`'s run loop on the main thread, libdispatch's main queue for
//! the hop back onto it, and the approved template glyphs (`glyphs/menubar-*@2x.png`, which macOS tints).

use std::cell::RefCell;

use dispatch2::{DispatchQueue, DispatchTime};
use nomo::base::paths::StatePaths;
use nomo::desktop::login_item::{LoginItemOs, Unsupported};
use nomo::desktop::menu::Link;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSPopover, NSPopoverBehavior, NSTextField,
    NSView, NSViewController,
};
use objc2_foundation::{NSPoint, NSRect, NSRectEdge, NSSize, NSString};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::app_service::AppService;

/// macOS keeps the menu live: a menu replaced while it is open stays as it was until it closes.
pub const REBUILD_MENU_ON_RING: bool = true;
/// The tooltip says the link state.
pub const TOOLTIP_FOLLOWS_LINK: bool = true;

/// Help: the notch, System Settings' "Allow in the Menu Bar" (macOS 26 and later), and Command-drag.
pub const HELP_PAGE: &str = "https://docs.nomo.gg/setup/mac#cant-see-icon";

/// The key `AppKit` keeps a Command-dragged icon's place under (`NSStatusItem Preferred Position <name>` in the
/// app's defaults). Without one it numbers status items by creation order (`Item-0`), which holds only while
/// this stays the one icon made once per launch. Never rename it: the place saved under the old name is lost.
pub const AUTOSAVE_NAME: &str = "gg.nomo.desktop.menubar";

/// `AppKit` places the status item a moment after it is made (its frame is empty until then): the first-launch
/// bubble waits this long (nanoseconds) before it points at it.
const PLACED_AFTER_NS: i64 = 1_000_000_000;
/// The first-launch bubble closes by itself after this long (nanoseconds), or at a click on the icon.
const BUBBLE_FOR_NS: i64 = 8_000_000_000;
/// The bubble's margin around its text, in points.
const BUBBLE_MARGIN: f64 = 12.0;

thread_local! {
    /// The first-launch bubble while it shows (main thread only).
    static BUBBLE: RefCell<Option<Retained<NSPopover>>> = const { RefCell::new(None) };
}

/// `AppKit`'s app, made on the main thread.
pub struct Platform {
    app: Retained<NSApplication>,
}

impl Platform {
    pub fn start() -> Result<Self, &'static str> {
        let mtm = MainThreadMarker::new().ok_or("not-main-thread")?;
        let app = NSApplication::sharedApplication(mtm);
        // A menu bar app: no Dock icon, no app menu.
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        Ok(Platform { app })
    }

    /// Run `AppKit` until Quit.
    pub fn run(self) {
        // NOMO_TEST_SHOW_MENU (screenshots, NOM-337): open the menu once at start and print where the icon is.
        // Half a second in, once AppKit has placed the status item (before that its frame is empty).
        if nomo::base::paths::process_env("NOMO_TEST_SHOW_MENU").is_some() {
            let _ =
                DispatchQueue::main().after(dispatch2::DispatchTime::NOW.time(500_000_000), || {
                    super::with_tray(|tray| {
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
        self.app.run();
    }
}

/// Run `job` on the main thread, after whatever it is doing now (a menu still open included).
pub fn on_main(job: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(job);
}

/// Run the first-launch bubble's `job` once `AppKit` has placed the status item (one deferred call, no timer).
pub fn when_placed(job: impl FnOnce() + Send + 'static) {
    let _ = DispatchQueue::main().after(DispatchTime::NOW.time(PLACED_AFTER_NS), job);
}

/// The first-launch bubble (NOM-398): an `NSPopover` under the status item, its two lines in one plain label. It
/// stays put while other apps come forward (the pairing page opens beside it) and closes after [`BUBBLE_FOR_NS`]
/// or at a click on the icon ([`close_bubble`]). All of it safe `AppKit` calls; the popover is freed as it closes.
pub fn show_bubble(icon: &TrayIcon, lines: [&str; 2]) -> Result<(), &'static str> {
    let mtm = MainThreadMarker::new().ok_or("not-main-thread")?;
    let button = icon
        .ns_status_item()
        .and_then(|item| item.button(mtm))
        .ok_or("no-status-item")?;
    // AppKit raises (an abort here, the marker never written: a crash at every start) when the button has no
    // window, and shows nothing when its window is off screen (the notch, or "Allow in the Menu Bar" off): both
    // are left for a later start.
    on_screen(button.window().map(|window| window.isVisible()))?;
    let label = NSTextField::labelWithString(&NSString::from_str(&lines.join("\n")), mtm);
    label.sizeToFit();
    label.setFrameOrigin(NSPoint::new(BUBBLE_MARGIN, BUBBLE_MARGIN));
    let text = label.frame().size;
    let size = NSSize::new(
        text.width + 2.0 * BUBBLE_MARGIN,
        text.height + 2.0 * BUBBLE_MARGIN,
    );
    let view = NSView::initWithFrame(mtm.alloc(), NSRect::new(NSPoint::new(0.0, 0.0), size));
    view.addSubview(&label);
    let content = NSViewController::new(mtm);
    content.setView(&view);
    let popover = NSPopover::new(mtm);
    popover.setContentViewController(Some(&content));
    popover.setContentSize(size);
    // Closed only by us: a transient popover would close the moment the pairing page takes the focus.
    popover.setBehavior(NSPopoverBehavior::ApplicationDefined);
    popover.showRelativeToRect_ofView_preferredEdge(button.bounds(), &button, NSRectEdge::MinY);
    BUBBLE.set(Some(popover));
    let _ = DispatchQueue::main().after(DispatchTime::NOW.time(BUBBLE_FOR_NS), close_bubble);
    Ok(())
}

/// The status item's window, if it has one, is on screen (`Some(visible)`): only then can a popover point at it.
fn on_screen(window: Option<bool>) -> Result<(), &'static str> {
    match window {
        None => Err("no-window"),
        Some(false) => Err("hidden"),
        Some(true) => Ok(()),
    }
}

/// Close the first-launch bubble if it shows.
pub fn close_bubble() {
    if let Some(popover) = BUBBLE.take() {
        popover.close();
    }
}

/// `SMAppService`, when this is the app bundle's companion (NOM-341); otherwise nothing to switch.
pub fn login_item(paths: &StatePaths) -> Box<dyn LoginItemOs> {
    match AppService::for_bundled_companion(paths) {
        Some(app) => Box::new(app),
        None => Box::new(Unsupported),
    }
}

/// No GUID: macOS remembers the status item by the app and [`AUTOSAVE_NAME`].
pub fn guid() -> Option<u128> {
    None
}

/// A status item that was made is shown.
#[expect(
    clippy::unnecessary_wraps,
    reason = "the same call as Windows' check, which can fail"
)]
pub fn shown(_icon: &TrayIcon, _glyph: Option<Icon>) -> Result<(), String> {
    Ok(())
}

pub fn with_glyph(builder: TrayIconBuilder, glyph: Icon) -> TrayIconBuilder {
    builder.with_icon_templated(glyph)
}

/// `set_icon_templated` re-sets the template flag with every new image.
pub fn set_glyph(icon: &TrayIcon, glyph: Icon) -> tray_icon::Result<()> {
    icon.set_icon_templated(Some(glyph))
}

// ---- the glyph: the approved template PNGs in ../glyphs (its README says how to regenerate them) ---------------

/// The menu bar glyph for a link state: 32 px drawn at 16 pt (2x), black on clear (a template: macOS tints
/// it). Decoded only when the state changes, never per frame. The error names the glyph and why.
pub fn glyph(_paths: &StatePaths, link: Link) -> Result<Icon, String> {
    let (rgba, width, height) = decode(glyph_png(link)).map_err(|e| format!("{link:?}: {e}"))?;
    Icon::from_rgba_with_scale(rgba, width, height, 2.0).map_err(|e| format!("{link:?}: {e}"))
}

/// Connected: the app icon's three arcs and the blob, eyes open. Otherwise: no arcs, a "zZ", eyes "- -".
fn glyph_png(link: Link) -> &'static [u8] {
    match link {
        Link::Connected => include_bytes!("../glyphs/menubar-connected@2x.png"),
        Link::Reconnecting | Link::NotPaired => {
            include_bytes!("../glyphs/menubar-disconnected@2x.png")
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The bubble shows only by a status item whose window exists and is on screen; otherwise it waits for a
    /// later start (no marker).
    #[test]
    fn the_bubble_needs_an_icon_on_screen() {
        assert_eq!(on_screen(None), Err("no-window"));
        assert_eq!(on_screen(Some(false)), Err("hidden"));
        assert_eq!(on_screen(Some(true)), Ok(()));
    }

    #[test]
    fn each_state_gets_its_glyph() {
        let connected: &[u8] = include_bytes!("../glyphs/menubar-connected@2x.png");
        let asleep: &[u8] = include_bytes!("../glyphs/menubar-disconnected@2x.png");
        assert_eq!(glyph_png(Link::Connected), connected);
        assert_eq!(glyph_png(Link::Reconnecting), asleep);
        assert_eq!(glyph_png(Link::NotPaired), asleep);
        assert_ne!(connected, asleep);
        assert_ne!(
            decode(connected).unwrap().0,
            decode(asleep).unwrap().0,
            "the two glyphs draw different pixels"
        );
        let paths = StatePaths::at("/nonexistent");
        for link in [Link::Connected, Link::Reconnecting, Link::NotPaired] {
            assert!(glyph(&paths, link).is_ok(), "{link:?}");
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
