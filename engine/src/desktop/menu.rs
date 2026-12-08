//! What the Nomo Desktop menu shows (NOM-337), read from the same state files `nomo status` reads. No UI
//! here: the menu (`src/bin/nomo-desktop/tray.rs`) turns these facts into items, and every action it offers
//! is a `nomo` command too (`pair`, `unpair`, `reset`, `usage on|off`, `cc-permission on|off`).

use std::fs::TryLockError;

use super::login_item::{self, Report};
use crate::base::clock::UnixMillis;
use crate::base::config;
use crate::base::paths::StatePaths;
use crate::base::{fsx, tier};
use crate::helper::ownership;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    pub link: Link,
    pub usage_on: bool,
    pub approvals: Approvals,
    pub start_at_login: bool,
}

/// Read the facts now.
pub fn read(paths: &StatePaths, now: UnixMillis) -> Facts {
    let link = if config::load_config(paths).is_none() {
        Link::NotPaired
    } else if helper_holds_lock(paths) && !outbox_stuck(paths, now) {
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
        start_at_login: login_item::report(paths) != Report::OptedOut,
    }
}

fn helper_holds_lock(paths: &StatePaths) -> bool {
    let path = ownership::instance_lock_path(&paths.watchdog_pid());
    ownership::open_lock_file(&path, false)
        .is_ok_and(|lock| matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock)))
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
        let facts = read(&paths, now);
        assert_eq!(
            facts,
            Facts {
                link: Link::NotPaired,
                usage_on: true,
                approvals: Approvals::On,
                start_at_login: true,
            }
        );
        crate::commands::usage::apply(&paths, crate::hold::approvals::Switch::Off).unwrap();
        crate::hold::approvals::apply(&paths, crate::hold::approvals::Switch::Off).unwrap();
        login_item::set_wanted(&paths, false).unwrap();
        let facts = read(&paths, now);
        assert!(!facts.usage_on && !facts.start_at_login);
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
        assert_eq!(read(&paths, now).link, Link::Reconnecting, "no helper");
        let lock =
            ownership::open_lock_file(&ownership::instance_lock_path(&paths.watchdog_pid()), true)
                .unwrap();
        lock.lock().unwrap();
        assert_eq!(read(&paths, now).link, Link::Connected);
        std::fs::create_dir_all(paths.outbox_dir()).unwrap();
        let frame = |at: i64, n: u32| paths.outbox_dir().join(format!("{at:013}-1-{n}.json"));
        std::fs::write(frame(now.0 - 1_000, 1), b"").unwrap();
        assert_eq!(read(&paths, now).link, Link::Connected, "a fresh event");
        std::fs::write(frame(now.0 - 31_000, 2), b"").unwrap();
        assert_eq!(read(&paths, now).link, Link::Reconnecting, "a stuck event");
    }
}
