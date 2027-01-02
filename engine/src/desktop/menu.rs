//! What the Nomo Desktop menu shows (NOM-337, Windows NOM-339), read from the same state files `nomo status`
//! reads, and the items it shows for them ([`entries`]). No UI here: the icon (`src/bin/nomo-desktop/tray.rs`,
//! the same code on macOS and Windows) turns these entries into native menu items, and every action it offers
//! is a `nomo` command too (`pair`, `unpair`, `reset`, `usage on|off`, `cc-permission on|off`, `setup --<agent>`).

use std::borrow::Cow;

use super::agents::{Rows, State};
use super::login_item::{self, LoginItemOs, OsState, Report};
use crate::base::clock::UnixMillis;
use crate::base::config;
use crate::base::paths::StatePaths;
use crate::base::{fsx, tier};
use crate::outbox::frame::parse_outbox_name;
use crate::setup::agents::{ALL, AgentId};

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
    /// Added, waiting for the user to allow it in the OS (macOS "Requires approval"). Shown with where to allow
    /// it, not clickable.
    NeedsApproval,
    /// Nothing to switch: this copy runs outside the Mac app bundle (from the disk image, a translocated copy, a
    /// build folder) or the Windows install folder, macOS 12, or the OS cannot be read. Not in the menu.
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    pub link: Link,
    pub usage_on: bool,
    pub approvals: Approvals,
    pub login: Login,
    /// macOS (NOM-341): a newer Nomo Desktop is out that this account cannot install where the app is
    /// (`self_update::update_by_hand`): "Update available" opens the download page. Never on Windows, whose
    /// per-user install folder always updates itself.
    pub update_by_hand: bool,
}

/// Start at login from Nomo's record (`report`, what the companion saw at its last sync) and what the OS says
/// right now (`os`, and `switched_off`: [`LoginItemOs::switched_off`]): the user may have switched the item off
/// in Task Manager since that sync, and the menu shows it at once. "Turned off in Windows Settings" only when
/// the OS's own switch says off; an item that is simply gone (deleted in regedit, by a cleaner) is plain off,
/// and a click adds it back ([`set_login`]). `Unsupported` means no item is possible here.
pub fn login_shown(report: Report, os: OsState, switched_off: bool) -> Login {
    match (report, os) {
        (_, OsState::Unsupported) => Login::Unavailable,
        // Nomo added it and the OS's switch reads off now: the record is only behind.
        (Report::TurnedOffInOs | Report::On, OsState::Off) if switched_off => Login::TurnedOffInOs,
        // Turned off in Nomo; or gone, or naming another program, without the OS's switch saying off.
        (Report::OptedOut, _)
        | (Report::TurnedOffInOs | Report::On | Report::NeedsApproval, OsState::Off) => Login::Off,
        // Waiting for the user's OK (macOS; an item the user switched off there reads off, not this).
        (Report::On | Report::NeedsApproval | Report::Unknown, OsState::NeedsApproval) => {
            Login::NeedsApproval
        }
        (Report::TurnedOffInOs, OsState::NeedsApproval) => Login::TurnedOffInOs,
        // On (switched back on in the OS since the record said off, too), or never added yet (unpaired, before
        // the first sync) and still wanted.
        (_, OsState::On) | (Report::Unknown, OsState::Off) => Login::On,
    }
}

/// Read the facts now. `os`: the companion's own view of its login item (Windows: the Run key).
pub fn read(paths: &StatePaths, now: UnixMillis, os: &dyn LoginItemOs) -> Facts {
    read_with_login(paths, now, login_now(paths, os))
}

/// Start at login now: Nomo's record and the OS's word (macOS: an XPC round trip to the login items service).
pub fn login_now(paths: &StatePaths, os: &dyn LoginItemOs) -> Login {
    login_shown(login_item::report(paths), os.state(), os.switched_off())
}

/// The facts with start at login as given (a doorbell ring keeps what the menu shows: the OS is asked again
/// when the menu opens and after each action, never at every change in the state folder).
pub fn read_with_login(paths: &StatePaths, now: UnixMillis, login: Login) -> Facts {
    let approvals = if tier::is_free_mode(paths, now) {
        Approvals::FreePlan
    } else if tier::local_approvals(paths) == tier::Approvals::On {
        Approvals::On
    } else {
        Approvals::Paused
    };
    Facts {
        link: link(paths, now),
        usage_on: !fsx::flag_exists(&paths.no_usage()),
        approvals,
        login,
        update_by_hand: cfg!(target_os = "macos")
            && super::self_update::update_by_hand(paths).is_some(),
    }
}

/// Only the phone link (the glyph's state): all a doorbell ring needs where the menu is not rebuilt.
pub fn link(paths: &StatePaths, now: UnixMillis) -> Link {
    if config::load_config(paths).is_none() {
        Link::NotPaired
    } else if super::helper_alive(paths) && !outbox_stuck(paths, now) {
        Link::Connected
    } else {
        Link::Reconnecting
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
    /// The "Coding agents" rows (NOM-341, [`super::agents`]): read as the menu opens and after an action.
    pub agents: Rows,
}

/// One menu item: its id is what a click hands back to the icon's `act`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: &'static str,
    /// Borrowed for every fixed item; only an agent's row is built ("Cursor: set up").
    pub text: Cow<'static, str>,
    pub enabled: bool,
    /// A check mark item, and whether it is ticked.
    pub checked: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Item(Item),
    Separator,
    /// A two-step action: the submenu, then its items (one, or two for an agent that needs Git).
    Submenu {
        text: Cow<'static, str>,
        enabled: bool,
        items: Vec<Item>,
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
/// macOS only (Windows never asks).
/// "Login Items" up to macOS 14, "Login Items & Extensions" from macOS 15: both start with the words named.
const LOGIN_NEEDS_APPROVAL_TEXT: &str =
    "Start at login: allow Nomo in System Settings, under General > Login Items";

/// macOS: the app cannot update itself where it is (`Facts::update_by_hand`); the click opens the download page.
const UPDATE_BY_HAND_TEXT: &str = "Update available: download the new Nomo…";

/// An agent that needs Git (NOM-400): Windows opens Git for Windows' download page ([`GET_GIT_PAGE`]); macOS
/// asks the system to install Apple's command line tools, which hold Git.
const GET_GIT_TEXT: &str = if cfg!(windows) {
    "Get Git for Windows…"
} else {
    "Get Git…"
};

/// Where "Get Git for Windows…" goes.
pub const GET_GIT_PAGE: &str = "https://git-scm.com/download/win";

/// A plain item with fixed text.
fn item(id: &'static str, text: &'static str, enabled: bool) -> Entry {
    Entry::Item(Item {
        id,
        text: Cow::Borrowed(text),
        enabled,
        checked: None,
    })
}

/// The version the person is running, a grey line above Quit.
const VERSION_TEXT: &str = concat!("Nomo ", env!("NOMO_PLUGIN_VERSION"));

/// THE MENU, top to bottom, for `view`: the same items and states on macOS and Windows.
pub fn entries(view: View) -> Vec<Entry> {
    let View {
        facts,
        busy,
        reset_failed,
        agents,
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
            text: Cow::Borrowed("Unpair"),
            enabled: idle,
            items: vec![Item {
                id: "unpair",
                text: Cow::Borrowed("Unpair this computer"),
                enabled: idle,
                checked: None,
            }],
        }
    } else {
        item("pair", "Pair with iPhone…", idle)
    };
    // Turned off in the OS, or waiting for the user's OK there: shown, not clickable (Nomo never switches it on
    // there; the user does, where the text says).
    let login = match facts.login {
        Login::TurnedOffInOs => Some(Item {
            id: "login",
            text: Cow::Borrowed(LOGIN_TURNED_OFF_TEXT),
            enabled: false,
            checked: Some(false),
        }),
        Login::NeedsApproval => Some(Item {
            id: "login",
            text: Cow::Borrowed(LOGIN_NEEDS_APPROVAL_TEXT),
            enabled: false,
            checked: Some(false),
        }),
        Login::Unavailable => None,
        on_or_off => Some(Item {
            id: "login",
            text: Cow::Borrowed(LOGIN_TEXT),
            enabled: true,
            checked: Some(on_or_off == Login::On),
        }),
    };
    let mut entries = vec![item("status", status, false), Entry::Separator];
    entries.extend(agent_entries(agents));
    entries.extend([
        Entry::Separator,
        Entry::Item(Item {
            id: "usage",
            text: Cow::Borrowed("Send usage from this computer"),
            enabled: paired && idle,
            checked: Some(facts.usage_on),
        }),
        approvals,
        Entry::Separator,
        link,
        item("reset", "Reset stuck sessions", idle),
    ]);
    // Held up by another reset, or by this very Nomo Desktop stuck mid-start: a restart lets go of that.
    if reset_failed && idle {
        entries.push(item(
            "reset-failed",
            "Reset didn't run (held up): try again, or quit and reopen Nomo",
            false,
        ));
    }
    entries.push(Entry::Separator);
    let update = facts
        .update_by_hand
        .then(|| item("update", UPDATE_BY_HAND_TEXT, true));
    entries.extend(update.into_iter().chain(login.map(Entry::Item)));
    entries.extend([
        item("help", "Help", true),
        Entry::Separator,
        item("version", VERSION_TEXT, false),
        item("quit", "Quit Nomo", true),
    ]);
    entries
}

/// The "Coding agents" section (NOM-341): a heading, then one row per agent on this computer. A set-up row is
/// ticked and greyed (nothing to do); one that needs the user opens a submenu with its one action, so a click
/// that writes to an agent's settings is always a deliberate second step. While a run is setting up an agent,
/// no other run can start (the icon also refuses one), so every action waits.
fn agent_entries(agents: Rows) -> Vec<Entry> {
    let mut entries = vec![Entry::Item(Item {
        id: "agents",
        text: Cow::Borrowed("Coding agents"),
        enabled: false,
        checked: None,
    })];
    let running = agents.contains(&Some(State::SettingUp));
    for (agent, state) in ALL.into_iter().zip(agents) {
        let Some(state) = state else {
            continue;
        };
        let name = agent.label();
        let (row, action) = agent_ids(agent);
        let shown = |text: String, checked| {
            Entry::Item(Item {
                id: row,
                text: Cow::Owned(text),
                enabled: false,
                checked,
            })
        };
        let action_item = |id, text| Item {
            id,
            text,
            enabled: !running,
            checked: None,
        };
        let submenu = |text: String, items| Entry::Submenu {
            text: Cow::Owned(text),
            enabled: !running,
            items,
        };
        entries.push(match state {
            State::SettingUp => shown(format!("{name}: setting up…"), None),
            State::SetUp => shown(format!("{name}: set up"), Some(true)),
            State::NotOnThisOs => shown(format!("{name}: not on Windows yet"), None),
            State::NotSetUp => submenu(
                format!("{name}: not set up"),
                vec![action_item(action, Cow::Owned(format!("Set up {name}")))],
            ),
            State::Failed => submenu(
                format!("{name}: couldn't set up"),
                vec![action_item(action, Cow::Borrowed("Try again"))],
            ),
            State::NeedsGit => submenu(
                format!("{name}: needs Git"),
                vec![
                    action_item("get-git", Cow::Borrowed(GET_GIT_TEXT)),
                    action_item(action, Cow::Borrowed("Try again")),
                ],
            ),
        });
    }
    if entries.len() == 1 {
        entries.push(Entry::Item(Item {
            id: "agents-none",
            text: Cow::Borrowed("No coding agents found on this computer"),
            enabled: false,
            checked: None,
        }));
    }
    entries
}

/// An agent's row id, and its action's: `setup-<agent>` runs `nomo setup --json --<agent>` ([`agent_to_set_up`]).
const fn agent_ids(agent: AgentId) -> (&'static str, &'static str) {
    match agent {
        AgentId::Claude => ("agent-claude", "setup-claude"),
        AgentId::Codex => ("agent-codex", "setup-codex"),
        AgentId::OpenCode => ("agent-opencode", "setup-opencode"),
        AgentId::Cursor => ("agent-cursor", "setup-cursor"),
        AgentId::Antigravity => ("agent-antigravity", "setup-antigravity"),
        AgentId::Devin => ("agent-devin", "setup-devin"),
        AgentId::Muse => ("agent-muse", "setup-muse"),
    }
}

/// The agent a clicked item id asks to set up.
pub fn agent_to_set_up(id: &str) -> Option<AgentId> {
    id.strip_prefix("setup-").and_then(AgentId::from_id)
}

/// The menu's "Start at login" click: the user's switch ([`login_item::set_wanted`]), then the rule at once
/// with the companion's OS side, so turning it off removes the item now (Windows: the Run value). True when
/// the companion should then quit: on Windows it runs only to start at sign-in and show this icon, so turning
/// it off stops it too, and the helper idles out as it does without a companion (NOM-339). On macOS it stays
/// until Quit, like any menu bar app.
///
/// Turning it on where the item is simply gone (deleted by something other than Nomo, or naming another
/// program; the OS's own switch not off) is the user asking for it back: Nomo forgets its record of the
/// item, so the sync adds it again. Task Manager's switch lives apart from the value (`StartupApproved`), so
/// an "off" there still applies to the value added back. An item Nomo itself took off the list is put back
/// as the sync always does (still switched off, `login-item-switch`).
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
    let gone = os.state() == OsState::Off && !os.switched_off();
    if on && gone && !paths.login_item_switch().exists() {
        login_item::forget_added(paths);
        login_item::forget_turned_off(paths);
    }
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
                login: Login::Unavailable,
                update_by_hand: false,
            }
        );
        assert_eq!(
            read(&paths, now, &OsLooksOff).login,
            Login::On,
            "not added yet"
        );
        crate::commands::usage::apply(&paths, crate::hold::approvals::Switch::Off).unwrap();
        crate::hold::approvals::apply(&paths, crate::hold::approvals::Switch::Off).unwrap();
        login_item::set_wanted(&paths, false).unwrap();
        let facts = read(&paths, now, &OsLooksOff);
        assert!(!facts.usage_on);
        assert_eq!(facts.login, Login::Off);
        assert_eq!(facts.approvals, Approvals::Paused);
    }

    /// An OS with a login item that is not registered.
    struct OsLooksOff;

    impl LoginItemOs for OsLooksOff {
        fn state(&self) -> OsState {
            OsState::Off
        }
        fn register(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
        fn unregister(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::Unsupported.into())
        }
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
        update_by_hand: false,
    };

    fn view(facts: Facts) -> View {
        View {
            facts,
            busy: None,
            reset_failed: false,
            agents: [None; ALL.len()],
        }
    }

    fn items(view: View) -> Vec<Item> {
        entries(view)
            .into_iter()
            .flat_map(|e| match e {
                Entry::Item(item) => vec![item],
                Entry::Submenu { items, .. } => items,
                Entry::Separator => Vec::new(),
            })
            .collect()
    }

    fn find(view: View, id: &str) -> Option<Item> {
        items(view).into_iter().find(|i| i.id == id)
    }

    #[test]
    fn task_managers_switch_shows_and_wins_over_a_stale_record() {
        use OsState::{NeedsApproval, Off, On, Unsupported};
        for os in [On, Off, NeedsApproval] {
            assert_eq!(
                login_shown(Report::OptedOut, os, false),
                Login::Off,
                "{os:?}"
            );
        }
        assert_eq!(login_shown(Report::On, On, false), Login::On);
        assert_eq!(
            login_shown(Report::On, Off, true),
            Login::TurnedOffInOs,
            "switched off in Task Manager since the last sync"
        );
        assert_eq!(
            login_shown(Report::TurnedOffInOs, Off, true),
            Login::TurnedOffInOs
        );
        for report in [Report::On, Report::TurnedOffInOs, Report::NeedsApproval] {
            assert_eq!(
                login_shown(report, Off, false),
                Login::Off,
                "gone, not by the user's switch: plain off ({report:?})"
            );
        }
        assert_eq!(
            login_shown(Report::TurnedOffInOs, On, false),
            Login::On,
            "switched back on there"
        );
        assert_eq!(
            login_shown(Report::Unknown, Off, false),
            Login::On,
            "not added yet"
        );
        for report in [Report::NeedsApproval, Report::Unknown, Report::On] {
            assert_eq!(
                login_shown(report, NeedsApproval, false),
                Login::NeedsApproval,
                "{report:?}"
            );
        }
        // Unsupported: no item possible here (hidden), whatever the record says.
        for report in [
            Report::OptedOut,
            Report::On,
            Report::TurnedOffInOs,
            Report::NeedsApproval,
            Report::Unknown,
        ] {
            assert_eq!(
                login_shown(report, Unsupported, false),
                Login::Unavailable,
                "{report:?}"
            );
        }
    }

    #[test]
    fn the_menu_follows_the_facts() {
        let ids: Vec<&str> = items(view(FACTS)).iter().map(|i| i.id).collect();
        assert_eq!(
            ids,
            [
                "status",
                "agents",
                "agents-none",
                "usage",
                "approvals",
                "unpair",
                "reset",
                "login",
                "help",
                "version",
                "quit"
            ]
        );
        let status = find(view(FACTS), "status").unwrap();
        assert_eq!(status.text, "🟢 Connected to your iPhone");
        assert!(!status.enabled);
        assert_eq!(find(view(FACTS), "usage").unwrap().checked, Some(true));
        assert_eq!(find(view(FACTS), "login").unwrap().checked, Some(true));
        let version = find(view(FACTS), "version").unwrap();
        assert_eq!(
            version.text,
            format!("Nomo {}", crate::base::version::PLUGIN_VERSION)
        );
        assert!(!version.enabled);
        // Unpair takes two steps: a submenu, then its item.
        assert!(entries(view(FACTS)).iter().any(|e| matches!(
            e,
            Entry::Submenu { text, enabled: true, items } if text == "Unpair" && items.iter().map(|i| i.id).eq(["unpair"])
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
            update_by_hand: false,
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

        // A Mac app this account cannot update: "Update available", clickable, above start at login.
        assert!(find(view(FACTS), "update").is_none());
        let by_hand = view(Facts {
            update_by_hand: true,
            ..FACTS
        });
        let update = find(by_hand, "update").unwrap();
        assert!(update.enabled && update.text.starts_with("Update available"));
        let ids: Vec<&str> = items(by_hand).iter().map(|i| i.id).collect();
        assert_eq!(
            ids[ids.len() - 5..],
            ["update", "login", "help", "version", "quit"]
        );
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
        assert!(
            find(
                view(Facts {
                    login: Login::Unavailable,
                    ..FACTS
                }),
                "login"
            )
            .is_none(),
            "nothing to switch: not in the menu"
        );
        assert_eq!(login.checked, Some(false));
        let waiting = find(
            view(Facts {
                login: Login::NeedsApproval,
                ..FACTS
            }),
            "login",
        )
        .unwrap();
        assert_eq!((waiting.enabled, waiting.checked), (false, Some(false)));
        assert!(
            waiting
                .text
                .ends_with("System Settings, under General > Login Items"),
            "says where to allow it: {}",
            waiting.text
        );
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
        assert_eq!(ids.get(7), Some(&"reset-failed"), "right below Reset");
    }

    fn with_agents(rows: &[(AgentId, State)]) -> View {
        let mut agents = [None; ALL.len()];
        for &(agent, state) in rows {
            if let Some(row) = agents.get_mut(agent.index()) {
                *row = Some(state);
            }
        }
        View {
            agents,
            ..view(FACTS)
        }
    }

    /// The design (NOM-341 mockups): a heading, a ticked greyed row per set-up agent, a submenu with one action
    /// for an agent that needs the user, greyed rows while setting up and for an agent not on this OS.
    #[test]
    fn the_agents_section_follows_the_rows() {
        let shown = entries(with_agents(&[
            (AgentId::Claude, State::SetUp),
            (AgentId::Codex, State::SettingUp),
            (AgentId::OpenCode, State::NotSetUp),
            (AgentId::Cursor, State::Failed),
            (AgentId::Antigravity, State::NotOnThisOs),
            (AgentId::Devin, State::NeedsGit),
        ]));
        let section: Vec<Entry> = shown
            .iter()
            .skip_while(|e| !matches!(e, Entry::Item(Item { id: "agents", .. })))
            .take_while(|e| **e != Entry::Separator)
            .cloned()
            .collect();
        let row = |id, text: &'static str, checked| {
            Entry::Item(Item {
                id,
                text: Cow::Borrowed(text),
                enabled: false,
                checked,
            })
        };
        // Codex is setting up: no other run may start, so every action waits.
        let action = |id, text: &'static str| Item {
            id,
            text: Cow::Borrowed(text),
            enabled: false,
            checked: None,
        };
        let submenu = |text: &'static str, items| Entry::Submenu {
            text: Cow::Borrowed(text),
            enabled: false,
            items,
        };
        assert_eq!(
            section,
            [
                row("agents", "Coding agents", None),
                row("agent-claude", "Claude Code: set up", Some(true)),
                row("agent-codex", "OpenAI Codex: setting up…", None),
                submenu(
                    "OpenCode: not set up",
                    vec![action("setup-opencode", "Set up OpenCode")]
                ),
                submenu(
                    "Cursor: couldn't set up",
                    vec![action("setup-cursor", "Try again")]
                ),
                row("agent-antigravity", "Antigravity: not on Windows yet", None),
                // NOM-400: the reason, how to get Git, and the retry.
                submenu(
                    "Devin: needs Git",
                    vec![
                        action("get-git", GET_GIT_TEXT),
                        action("setup-devin", "Try again")
                    ]
                ),
            ]
        );
        let one = entries(with_agents(&[(AgentId::Claude, State::SetUp)]));
        assert!(
            !one.iter().any(|e| matches!(
                e,
                Entry::Submenu { text, .. } if text.starts_with("Devin")
            ) || matches!(
                e,
                Entry::Item(Item {
                    id: "agent-devin",
                    ..
                })
            )),
            "an agent not on this computer is left out"
        );
    }

    #[test]
    fn an_action_is_offered_only_while_no_run_is_going() {
        let idle = entries(with_agents(&[
            (AgentId::Claude, State::NeedsGit),
            (AgentId::Devin, State::NotSetUp),
        ]));
        let actions: Vec<(&str, bool)> = idle
            .iter()
            .filter_map(|e| match e {
                Entry::Submenu { enabled, items, .. } => Some(
                    items
                        .iter()
                        .map(|item| (item.id, *enabled && item.enabled))
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .filter(|(id, _)| id.starts_with("setup-"))
            .collect();
        assert_eq!(actions, [("setup-claude", true), ("setup-devin", true)]);
        assert_eq!(
            agent_to_set_up("get-git"),
            None,
            "opens a page, never a setup"
        );
        assert_eq!(agent_to_set_up("setup-devin"), Some(AgentId::Devin));
        assert_eq!(agent_to_set_up("setup-nomo"), None);
        assert_eq!(agent_to_set_up("agent-devin"), None);
    }

    #[test]
    fn no_agents_on_this_computer_is_one_greyed_line() {
        let item = find(view(FACTS), "agents-none").unwrap();
        assert_eq!(item.text, "No coding agents found on this computer");
        assert!(!item.enabled);
        assert!(
            find(
                with_agents(&[(AgentId::Claude, State::SetUp)]),
                "agents-none"
            )
            .is_none()
        );
    }
}
