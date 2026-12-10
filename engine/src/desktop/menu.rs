//! What the Nomo Desktop menu shows (NOM-337, Windows NOM-339), read from the same state files `nomo status`
//! reads, and the items it shows for them ([`entries`]). No UI here: the icon (`src/bin/nomo-desktop/tray.rs`,
//! the same code on macOS and Windows) turns these entries into native menu items, and every action it offers
//! is a `nomo` command too (`pair`, `unpair`, `reset`, `usage on|off`, `cc-permission on|off`).

use super::login_item::{self, LoginItemOs, OsState, Report};
use crate::base::clock::UnixMillis;
use crate::base::config;
use crate::base::paths::StatePaths;
use crate::base::{fsx, tier};
use crate::outbox::frame::parse_outbox_name;

/// A frame older than this in the outbox means the helper is not getting through: "Reconnecting…".
const STUCK_FRAME_MS: i64 = 30_000;

/// The phone link, as the menu's first line says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    NotPaired,
    Connected,
    /// Paired, but the helper is not running yet, or an event has waited more than 30 s.
    Reconnecting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approvals {
    On,
    Paused,
    /// A free pairing never sends prompts to the phone: nothing to pause.
    FreePlan,
}

/// Start at login, as the menu shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    On,
    /// The user turned it off in Nomo (`no-login-item`).
    Off,
    /// The user (or the OS) turned it off in the OS's own settings (Windows: Task Manager's switch,
    /// `StartupApproved\Run`). Shown, never switched back on by Nomo: the user switches it on where they
    /// switched it off.
    TurnedOffInOs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    pub link: Link,
    pub usage_on: bool,
    pub approvals: Approvals,
    pub login: Login,
}

/// Start at login from Nomo's record (`report`, what the companion saw at its last sync) and what the OS says
/// right now (`os`): the user may have switched the item off in Task Manager since that sync, and the menu
/// shows it at once. On macOS until NOM-341 `os` is always `Unsupported`, so the record alone decides.
pub fn login_shown(report: Report, os: OsState) -> Login {
    match (report, os) {
        (Report::OptedOut, _) => Login::Off,
        // Switched back on in the OS since the record said off.
        (Report::TurnedOffInOs, OsState::On) => Login::On,
        // Nomo added it and the OS reads it off now: the record is only behind.
        (Report::TurnedOffInOs, _) | (Report::On, OsState::Off) => Login::TurnedOffInOs,
        // Never added yet (unpaired, before the first sync) is still wanted.
        (Report::On | Report::NeedsApproval | Report::Unknown, _) => Login::On,
    }
}

/// Read the facts now. `os`: the companion's own view of its login item (Windows: the Run key).
pub fn read(paths: &StatePaths, now: UnixMillis, os: &dyn LoginItemOs) -> Facts {
    let link = if config::load_config(paths).is_none() {
        Link::NotPaired
    } else if super::helper_alive(paths) && !outbox_stuck(paths, now) {
        Link::Connected
    } else {
        Link::Reconnecting
    };
    let approvals = if tier::is_free_mode(paths, now) {
        Approvals::FreePlan
    } else if tier::local_approvals(paths) == tier::Approvals::On {
        Approvals::On
    } else {
        Approvals::Paused
    };
    Facts {
        link,
        usage_on: !fsx::flag_exists(&paths.no_usage()),
        approvals,
        login: login_shown(login_item::report(paths), os.state()),
    }
}

/// A `nomo` command the menu started and is waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Pairing,
    Unpairing,
    Resetting,
}

/// What the menu shows: rebuilt only when this changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub facts: Facts,
    pub busy: Option<Busy>,
    /// The menu's last reset did not run (NOM-345: `reset.lock` stayed held, by another reset or by this
    /// Nomo Desktop's own stuck keeper), until the next reset from the menu.
    pub reset_failed: bool,
}

/// One menu item: its id is what a click hands back to the icon's `act`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item {
    pub id: &'static str,
    pub text: &'static str,
    pub enabled: bool,
    /// A check mark item, and whether it is ticked.
    pub checked: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Item(Item),
    Separator,
    /// A two-step action: the submenu, then its one item.
    Submenu {
        text: &'static str,
        enabled: bool,
        item: Item,
    },
}

/// The words for start at login: Windows says "Start with Windows" (the NOM-337 design), macOS "Start at login".
const LOGIN_TEXT: &str = if cfg!(windows) {
    "Start with Windows"
} else {
    "Start at login"
};
const LOGIN_TURNED_OFF_TEXT: &str = if cfg!(windows) {
    "Start with Windows: turned off in Windows Settings"
} else {
    "Start at login: turned off in System Settings"
};

/// THE MENU, top to bottom, for `view`: the same items and states on macOS and Windows.
pub fn entries(view: View) -> Vec<Entry> {
    let View {
        facts,
        busy,
        reset_failed,
    } = view;
    let paired = facts.link != Link::NotPaired;
    let idle = busy.is_none();
    let item = |id, text, enabled| {
        Entry::Item(Item {
            id,
            text,
            enabled,
            checked: None,
        })
    };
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
    let approvals = match facts.approvals {
        Approvals::On => item("approvals", "Pause approvals", paired && idle),
        Approvals::Paused => item("approvals", "Resume approvals", paired && idle),
        Approvals::FreePlan => item(
            "approvals",
            "Approvals: free plan, prompts stay on this computer",
            false,
        ),
    };
    let link = if paired {
        Entry::Submenu {
            text: "Unpair",
            enabled: idle,
            item: Item {
                id: "unpair",
                text: "Unpair this computer",
                enabled: idle,
                checked: None,
            },
        }
    } else {
        item("pair", "Pair with iPhone…", idle)
    };
    // Turned off in the OS: shown, not clickable (Nomo never switches it back on there).
    let login = Entry::Item(match facts.login {
        Login::TurnedOffInOs => Item {
            id: "login",
            text: LOGIN_TURNED_OFF_TEXT,
            enabled: false,
            checked: Some(false),
        },
        on_or_off => Item {
            id: "login",
            text: LOGIN_TEXT,
            enabled: true,
            checked: Some(on_or_off == Login::On),
        },
    });
    let mut entries = vec![
        item("status", status, false),
        Entry::Separator,
        Entry::Item(Item {
            id: "usage",
            text: "Send usage from this computer",
            enabled: paired && idle,
            checked: Some(facts.usage_on),
        }),
        approvals,
        Entry::Separator,
        link,
        item("reset", "Reset stuck sessions", idle),
    ];
    // Held up by another reset, or by this very Nomo Desktop stuck mid-start: a restart lets go of that.
    if reset_failed && idle {
        entries.push(item(
            "reset-failed",
            "Reset didn't run (held up): try again, or quit and reopen Nomo Desktop",
            false,
        ));
    }
    entries.extend([
        Entry::Separator,
        login,
        item("help", "Help", true),
        Entry::Separator,
        item("quit", "Quit Nomo Desktop", true),
    ]);
    entries
}

/// The menu's "Start at login" click: the user's switch ([`login_item::set_wanted`]), then the rule at once
/// with the companion's OS side, so turning it off removes the item now (Windows: the Run value). True when
/// the companion should then quit: on Windows it runs only to start at sign-in and show this icon, so turning
/// it off stops it too, and the helper idles out as it does without a companion (NOM-339). On macOS it stays
/// until Quit, like any menu bar app.
///
/// # Errors
///
/// Writing the opt-out failed (nothing else changed).
pub fn set_login(
    paths: &StatePaths,
    on: bool,
    paired: bool,
    os: &mut dyn LoginItemOs,
) -> std::io::Result<bool> {
    login_item::set_wanted(paths, on)?;
    login_item::sync(paths, paired, os);
    Ok(!on && cfg!(windows))
}

fn outbox_stuck(paths: &StatePaths, now: UnixMillis) -> bool {
    std::fs::read_dir(paths.outbox_dir()).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(parse_outbox_name)
                .is_some_and(|frame| now.0 - frame.written_at > STUCK_FRAME_MS)
        })
    })
}

#[cfg(test)]
// Unix only for now: the rig pairs through the same 0600 file writes as the other Unix-only tests.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    #[test]
    fn the_facts_follow_the_state_files() {
        let dir = TestDir::new("menu-facts");
        let paths = StatePaths::at(dir.path());
        let now = UnixMillis(1_800_000_000_000);
        let facts = read(&paths, now, &login_item::Unsupported);
        assert_eq!(
            facts,
            Facts {
                link: Link::NotPaired,
                usage_on: true,
                approvals: Approvals::On,
                login: Login::On,
            }
        );
        crate::commands::usage::apply(&paths, crate::hold::approvals::Switch::Off).unwrap();
        crate::hold::approvals::apply(&paths, crate::hold::approvals::Switch::Off).unwrap();
        login_item::set_wanted(&paths, false).unwrap();
        let facts = read(&paths, now, &login_item::Unsupported);
        assert!(!facts.usage_on);
        assert_eq!(facts.login, Login::Off);
        assert_eq!(facts.approvals, Approvals::Paused);
    }

    #[test]
    fn paired_is_connected_only_with_the_helper_holding_its_lock_and_no_stuck_event() {
        let dir = TestDir::new("menu-link");
        let paths = StatePaths::at(dir.path());
        crate::base::config::write_completed_config(
            &paths.config(),
            "http://127.0.0.1:9",
            &crate::base::config::PairingId::parse("0123456789abcdef0123456789abcdef").unwrap(),
            &crate::base::config::PcSecret::new("secret"),
            &crate::crypto::SymmetricKey::from_slice(&[7; 32]).unwrap(),
            None,
        )
        .unwrap();
        let now = UnixMillis(1_800_000_000_000);
        assert_eq!(
            read(&paths, now, &login_item::Unsupported).link,
            Link::Reconnecting,
            "no helper"
        );
        let lock = crate::helper::ownership::open_lock_file(
            &crate::helper::ownership::instance_lock_path(&paths.watchdog_pid()),
            true,
        )
        .unwrap();
        lock.lock().unwrap();
        assert_eq!(
            read(&paths, now, &login_item::Unsupported).link,
            Link::Connected
        );
        std::fs::create_dir_all(paths.outbox_dir()).unwrap();
        let frame = |at: i64, n: u32| paths.outbox_dir().join(format!("{at:013}-1-{n}.json"));
        std::fs::write(frame(now.0 - 1_000, 1), b"").unwrap();
        assert_eq!(
            read(&paths, now, &login_item::Unsupported).link,
            Link::Connected,
            "a fresh event"
        );
        std::fs::write(frame(now.0 - 31_000, 2), b"").unwrap();
        assert_eq!(
            read(&paths, now, &login_item::Unsupported).link,
            Link::Reconnecting,
            "a stuck event"
        );
    }
}

/// The menu-state mapping, the same on every OS (NOM-339: one menu for macOS and Windows).
#[cfg(test)]
mod mapping {
    use super::*;

    const FACTS: Facts = Facts {
        link: Link::Connected,
        usage_on: true,
        approvals: Approvals::On,
        login: Login::On,
    };

    fn view(facts: Facts) -> View {
        View {
            facts,
            busy: None,
            reset_failed: false,
        }
    }

    fn items(view: View) -> Vec<Item> {
        entries(view)
            .into_iter()
            .filter_map(|e| match e {
                Entry::Item(item) | Entry::Submenu { item, .. } => Some(item),
                Entry::Separator => None,
            })
            .collect()
    }

    fn find(view: View, id: &str) -> Option<Item> {
        items(view).into_iter().find(|i| i.id == id)
    }

    #[test]
    fn task_managers_switch_shows_and_wins_over_a_stale_record() {
        use OsState::{NeedsApproval, Off, On, Unsupported};
        for os in [On, Off, NeedsApproval, Unsupported] {
            assert_eq!(login_shown(Report::OptedOut, os), Login::Off, "{os:?}");
        }
        assert_eq!(login_shown(Report::On, On), Login::On);
        assert_eq!(login_shown(Report::On, Unsupported), Login::On, "macOS");
        assert_eq!(
            login_shown(Report::On, Off),
            Login::TurnedOffInOs,
            "switched off in Task Manager since the last sync"
        );
        assert_eq!(
            login_shown(Report::TurnedOffInOs, Off),
            Login::TurnedOffInOs
        );
        assert_eq!(
            login_shown(Report::TurnedOffInOs, Unsupported),
            Login::TurnedOffInOs
        );
        assert_eq!(
            login_shown(Report::TurnedOffInOs, On),
            Login::On,
            "switched back on there"
        );
        assert_eq!(
            login_shown(Report::Unknown, Off),
            Login::On,
            "not added yet"
        );
        assert_eq!(login_shown(Report::NeedsApproval, NeedsApproval), Login::On);
    }

    #[test]
    fn the_menu_follows_the_facts() {
        let ids: Vec<&str> = items(view(FACTS)).iter().map(|i| i.id).collect();
        assert_eq!(
            ids,
            [
                "status",
                "usage",
                "approvals",
                "unpair",
                "reset",
                "login",
                "help",
                "quit"
            ]
        );
        let status = find(view(FACTS), "status").unwrap();
        assert_eq!(status.text, "🟢 Connected to your iPhone");
        assert!(!status.enabled);
        assert_eq!(find(view(FACTS), "usage").unwrap().checked, Some(true));
        assert_eq!(find(view(FACTS), "login").unwrap().checked, Some(true));
        // Unpair takes two steps: a submenu, then its item.
        assert!(entries(view(FACTS)).iter().any(|e| matches!(
            e,
            Entry::Submenu { text: "Unpair", enabled: true, item } if item.id == "unpair"
        )));

        let unpaired = Facts {
            link: Link::NotPaired,
            ..FACTS
        };
        assert!(find(view(unpaired), "unpair").is_none());
        assert!(find(view(unpaired), "pair").unwrap().enabled);
        assert!(
            !find(view(unpaired), "usage").unwrap().enabled,
            "nothing to send"
        );
        assert!(!find(view(unpaired), "approvals").unwrap().enabled);

        let off = Facts {
            usage_on: false,
            approvals: Approvals::Paused,
            login: Login::Off,
            link: Link::Reconnecting,
        };
        assert_eq!(find(view(off), "status").unwrap().text, "🟠 Reconnecting…");
        assert_eq!(find(view(off), "usage").unwrap().checked, Some(false));
        assert_eq!(
            find(view(off), "approvals").unwrap().text,
            "Resume approvals"
        );
        let login = find(view(off), "login").unwrap();
        assert_eq!((login.enabled, login.checked), (true, Some(false)));

        let free = Facts {
            approvals: Approvals::FreePlan,
            ..FACTS
        };
        assert!(!find(view(free), "approvals").unwrap().enabled);
    }

    #[test]
    fn turned_off_in_the_os_is_shown_and_never_clickable() {
        let login = find(
            view(Facts {
                login: Login::TurnedOffInOs,
                ..FACTS
            }),
            "login",
        )
        .unwrap();
        assert!(!login.enabled, "Nomo never switches it back on there");
        assert_eq!(login.checked, Some(false));
        let settings = if cfg!(windows) {
            "Windows Settings"
        } else {
            "System Settings"
        };
        assert!(
            login.text.ends_with(&format!("turned off in {settings}")),
            "{}",
            login.text
        );
    }

    #[test]
    fn a_running_command_greys_out_the_actions_until_it_ends() {
        for (busy, status) in [
            (
                Busy::Pairing,
                "🟠 Pairing — scan the QR code in your browser",
            ),
            (Busy::Unpairing, "⚪ Unpairing…"),
            (Busy::Resetting, "🟠 Resetting…"),
        ] {
            let busy_view = View {
                busy: Some(busy),
                reset_failed: true,
                ..view(FACTS)
            };
            assert_eq!(find(busy_view, "status").unwrap().text, status);
            for id in ["usage", "approvals", "unpair", "reset"] {
                assert!(!find(busy_view, id).unwrap().enabled, "{busy:?} {id}");
            }
            for id in ["login", "help", "quit"] {
                assert!(find(busy_view, id).unwrap().enabled, "{busy:?} {id}");
            }
            assert!(find(busy_view, "reset-failed").is_none(), "only once idle");
        }
        let failed = View {
            reset_failed: true,
            ..view(FACTS)
        };
        let ids: Vec<&str> = items(failed).iter().map(|i| i.id).collect();
        assert_eq!(ids.get(5), Some(&"reset-failed"), "right below Reset");
    }
}
