//! The first-launch bubble by the menu bar / tray icon (NOM-398): the one sign, besides the OS's own login-item
//! notice, that the app started (its first launch opens no window). Shown once ever: the `icon-bubble` marker
//! in the state folder keeps it from coming back, at login or after an update. The bubble itself is the
//! companion's (`bin/nomo-desktop/tray/`); this is only what it says and whether it shows.

use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::version::PLUGIN_VERSION;
use crate::desktop::menu::Link;

/// The bubble's two lines for `link`, or `None` once it has been shown. A marker that is a link or cannot be
/// read still counts as shown: the bubble never nags.
pub fn first_launch(paths: &StatePaths, link: Link) -> Option<[&'static str; 2]> {
    if std::fs::symlink_metadata(paths.icon_bubble()).is_ok() {
        return None;
    }
    Some([
        "Nomo is running here.",
        match link {
            Link::NotPaired => "Click it to pair your iPhone.",
            Link::Connected | Link::Reconnecting => "Click it to see your status.",
        },
    ])
}

/// Never again: written once the OS took the bubble (an icon the taskbar has not taken yet gets it at a later
/// start). The version that showed it, for the record.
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

    /// Once: shown until recorded, then never, whatever the link.
    #[test]
    fn the_bubble_shows_once() {
        let dir = TestDir::new("desktop-bubble");
        let paths = StatePaths::at(dir.path());
        assert!(first_launch(&paths, Link::NotPaired).is_some());
        record_shown(&paths).unwrap();
        for link in [Link::NotPaired, Link::Connected, Link::Reconnecting] {
            assert_eq!(first_launch(&paths, link), None, "{link:?}");
        }
        assert_eq!(
            std::fs::read_to_string(paths.icon_bubble()).unwrap(),
            PLUGIN_VERSION
        );
    }

    /// Not paired: pair. Paired (connected or reconnecting): the status.
    #[test]
    fn the_second_line_follows_the_pairing() {
        let dir = TestDir::new("desktop-bubble-text");
        let paths = StatePaths::at(dir.path());
        assert_eq!(
            first_launch(&paths, Link::NotPaired),
            Some(["Nomo is running here.", "Click it to pair your iPhone."])
        );
        for link in [Link::Connected, Link::Reconnecting] {
            assert_eq!(
                first_launch(&paths, link),
                Some(["Nomo is running here.", "Click it to see your status."]),
                "{link:?}"
            );
        }
    }
}
