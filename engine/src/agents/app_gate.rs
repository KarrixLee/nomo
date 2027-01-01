//! Which agents the paired iPhone app can draw. An app that does not know an agent's wire literal draws its
//! rows as Claude Code, and nothing else tells this computer how old the app is. So an agent that arrived after
//! the apps people already have waits here: until the phone has named it in a sealed `app-agents` command
//! (`helper/commands.rs`), its hooks send no frame and hold nothing.
//!
//! The answer is kept per pairing: a new pairing may be another phone with an older app, so it starts closed.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::Agent;
use crate::base::config::PairingId;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{from_object_text, to_js_json};
use crate::base::paths::StatePaths;

/// The file is one short pairing id and a handful of agent ids.
const READ_LIMIT: usize = 4096;

/// `{"pairing":"<id>","agents":["muse"]}`.
#[derive(Serialize, Deserialize)]
struct Known {
    pairing: String,
    agents: Vec<String>,
}

/// Does this agent wait for the app at all? Every agent before Muse shipped with its app.
pub const fn waits_for_the_app(agent: Agent) -> bool {
    matches!(agent, Agent::Muse)
}

/// May this agent's rows go to the phone this computer is paired with?
pub fn open(paths: &StatePaths, pairing: &PairingId, agent: Agent) -> bool {
    !waits_for_the_app(agent)
        || read(&paths.app_agents()).is_some_and(|k| {
            k.pairing == pairing.as_str() && k.agents.iter().any(|a| a == agent.as_str())
        })
}

fn read(path: &Path) -> Option<Known> {
    let text = fsx::read_limited(path, READ_LIMIT).ok()?;
    let mut scratch = None;
    from_object_text(&text, &mut scratch)
}

/// Remember what the phone's app can draw. Only agents this build knows are kept, so the file stays small
/// whatever the command listed.
///
/// # Errors
///
/// The atomic write's I/O error.
pub fn remember(paths: &StatePaths, pairing: &PairingId, agents: &[String]) -> io::Result<()> {
    let known = Known {
        pairing: pairing.as_str().to_owned(),
        agents: Agent::ALL
            .into_iter()
            .filter(|a| waits_for_the_app(*a) && agents.iter().any(|n| n == a.as_str()))
            .map(|a| a.as_str().to_owned())
            .collect(),
    };
    let text = to_js_json(&known).map_err(io::Error::other)?;
    fsx::atomic_write(&paths.app_agents(), text.as_bytes(), Some(MODE_OWNER_ONLY))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    fn pairing(id: &str) -> PairingId {
        PairingId::parse(id).unwrap()
    }

    /// An app that never named Muse gets no Muse row (it would draw it as Claude Code); every older agent is
    /// untouched, and a new pairing starts closed again.
    #[test]
    fn muse_waits_for_an_app_that_named_it_and_for_this_pairing() {
        let dir = TestDir::new("appgate");
        let paths = StatePaths::at(dir.path());
        let a = pairing("0123456789abcdef0123456789abcdef");
        let b = pairing("fedcba9876543210fedcba9876543210");
        assert!(!open(&paths, &a, Agent::Muse), "never told: closed");
        for agent in Agent::ALL.into_iter().filter(|a| *a != Agent::Muse) {
            assert!(open(&paths, &a, agent), "{agent:?} never waits");
        }
        remember(&paths, &a, &["claude".to_owned(), "later".to_owned()]).unwrap();
        assert!(!open(&paths, &a, Agent::Muse), "an app that left Muse out");
        remember(&paths, &a, &["muse".to_owned(), "x".repeat(9000)]).unwrap();
        assert!(open(&paths, &a, Agent::Muse));
        assert!(!open(&paths, &b, Agent::Muse), "another pairing");
        std::fs::write(paths.app_agents(), "{\"agents\":\"muse\"}").unwrap();
        assert!(!open(&paths, &a, Agent::Muse), "a broken file is closed");
    }
}
