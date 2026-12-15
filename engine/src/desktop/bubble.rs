//! The first-launch bubble by the menu bar / tray icon (NOM-398): the one sign, besides the OS's own login-item
//! notice, that the app started (its first launch opens no window). Shown once ever: the `icon-bubble` marker
//! in the state folder keeps it from coming back, at login or after an update. The bubble itself is the
//! companion's (`bin/nomo-desktop/tray/`); this is only what it says and whether it shows.

use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::version::PLUGIN_VERSION;
use crate::desktop::menu::Link;

/// Windows' balloon title holds at most this many UTF-16 units, its NUL included (`NOTIFYICONDATAW::szInfoTitle`).
pub const WINDOWS_TITLE_UNITS: usize = 64;
/// Windows' balloon text holds at most this many UTF-16 units, its NUL included (`NOTIFYICONDATAW::szInfo`).
pub const WINDOWS_TEXT_UNITS: usize = 256;

/// The bubble's two lines for `link` on this OS, or `None` once it has been shown. A marker that is a link or
/// cannot be read still counts as shown: the bubble never nags.
pub fn first_launch(paths: &StatePaths, link: Link) -> Option<[&'static str; 2]> {
    if std::fs::symlink_metadata(paths.icon_bubble()).is_ok() {
        return None;
    }
    Some(lines(link, cfg!(windows)))
}

/// What the bubble says. macOS points at the icon itself. Windows shows a balloon as a notification in the
/// corner, not by the icon, which is usually among the hidden icons: its text says where to look. On Windows the
/// first line is the title.
fn lines(link: Link, windows: bool) -> [&'static str; 2] {
    let paired = link != Link::NotPaired;
    match (windows, paired) {
        (false, false) => ["Nomo is running here.", "Click it to pair your iPhone."],
        (false, true) => ["Nomo is running here.", "Click it to see your status."],
        (true, false) => [
            "Nomo is running",
            "Find its icon by the clock (under ^ if hidden). Click it to pair your iPhone.",
        ],
        (true, true) => [
            "Nomo is running",
            "Find its icon by the clock (under ^ if hidden). Click it to see your status.",
        ],
    }
}

/// Never again: written once the OS took the bubble (an icon the taskbar has not taken yet, or a menu bar item
/// that is hidden, gets it at a later start). The version that showed it, for the record.
///
/// # Errors
///
/// Writing the file failed.
pub fn record_shown(paths: &StatePaths) -> std::io::Result<()> {
    fsx::atomic_write(
        &paths.icon_bubble(),
        PLUGIN_VERSION.as_bytes(),
        Some(fsx::MODE_OWNER_ONLY),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    const LINKS: [Link; 3] = [Link::NotPaired, Link::Connected, Link::Reconnecting];

    /// Once: shown until recorded, then never, whatever the link.
    #[test]
    fn the_bubble_shows_once() {
        let dir = TestDir::new("desktop-bubble");
        let paths = StatePaths::at(dir.path());
        assert_eq!(
            first_launch(&paths, Link::NotPaired),
            Some(lines(Link::NotPaired, cfg!(windows)))
        );
        record_shown(&paths).unwrap();
        for link in LINKS {
            assert_eq!(first_launch(&paths, link), None, "{link:?}");
        }
        assert_eq!(
            std::fs::read_to_string(paths.icon_bubble()).unwrap(),
            PLUGIN_VERSION
        );
    }

    /// Not paired: pair. Paired (connected or reconnecting): the status. Windows says where the icon is.
    #[test]
    fn the_text_follows_the_pairing_and_the_os() {
        assert_eq!(
            lines(Link::NotPaired, false),
            ["Nomo is running here.", "Click it to pair your iPhone."]
        );
        assert_eq!(
            lines(Link::NotPaired, true),
            [
                "Nomo is running",
                "Find its icon by the clock (under ^ if hidden). Click it to pair your iPhone."
            ]
        );
        for link in [Link::Connected, Link::Reconnecting] {
            assert_eq!(
                lines(link, false),
                ["Nomo is running here.", "Click it to see your status."],
                "{link:?}"
            );
            assert_eq!(
                lines(link, true),
                [
                    "Nomo is running",
                    "Find its icon by the clock (under ^ if hidden). Click it to see your status."
                ],
                "{link:?}"
            );
        }
    }

    /// Every Windows string fits its balloon buffer whole, with room for the NUL: nothing is ever cut.
    #[test]
    fn the_windows_text_fits_the_balloon() {
        for link in LINKS {
            let [title, text] = lines(link, true);
            assert!(
                title.encode_utf16().count() < WINDOWS_TITLE_UNITS,
                "{title}"
            );
            assert!(text.encode_utf16().count() < WINDOWS_TEXT_UNITS, "{text}");
        }
    }
}
