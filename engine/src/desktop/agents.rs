//! The menu's "Coding agents" (NOM-341): which agents Nomo Desktop lists and in what state, when it sets them
//! up by itself (its first launch; on macOS also the first start after an app update), and the `nomo setup`
//! command line for each run. No UI and no process here: the icon (`src/bin/nomo-desktop/tray.rs`) starts the
//! runs and turns [`Rows`] into menu items ([`super::menu::entries`]).
//!
//! The rows come from the agents' own files (`nomo setup`'s detection: no process, no network), plus the list
//! of agents whose last run from here failed. "Setting up…" lives only in the running Nomo Desktop: after a
//! crash mid-run, the next start shows each agent's live state.

use std::path::{Path, PathBuf};

use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::version::{BUILD_STAMP, version_outranks};
use crate::setup::agents::{ALL, AgentId};
use crate::setup::ctx::Ctx;
use crate::setup::out::Out;

/// One value per agent, in [`ALL`]'s order (the picker's, the menu's).
pub type PerAgent<T> = [T; ALL.len()];

/// One agent's row in the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    SettingUp,
    SetUp,
    NotSetUp,
    /// The last run from here failed, and it is still not set up.
    Failed,
    /// Like [`State::Failed`], because this computer has no Git (NOM-400): the menu offers to get it.
    NeedsGit,
    /// Detected, but Nomo cannot set it up on this OS yet (Windows: all but Claude Code and OpenCode).
    NotOnThisOs,
}

/// What the menu lists: `None` for an agent not on this computer (left out).
pub type Rows = PerAgent<Option<State>>;

/// What the agent's files say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Found {
    pub detected: bool,
    /// Nomo is set up for it.
    pub installed: bool,
}

/// Nomo can set `agent` up on this OS.
pub const fn on_this_os(agent: AgentId) -> bool {
    !cfg!(windows) || agent.on_windows()
}

/// Why the last run from here failed for an agent, as the failure list keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failed {
    Plain,
    /// `nomo setup` said `"needs":"git"` (NOM-400).
    NeedsGit,
}

/// One agent's row. Live facts win over the failure list: an agent set up since (by a person, in a terminal)
/// reads "set up".
pub const fn state(
    agent: AgentId,
    found: Found,
    failed: Option<Failed>,
    running: bool,
) -> Option<State> {
    if !found.detected && !found.installed {
        return None;
    }
    Some(if !on_this_os(agent) {
        State::NotOnThisOs
    } else if running {
        State::SettingUp
    } else if found.installed {
        State::SetUp
    } else if let Some(failed) = failed {
        match failed {
            Failed::Plain => State::Failed,
            Failed::NeedsGit => State::NeedsGit,
        }
    } else {
        State::NotSetUp
    })
}

/// The agents' files now: the same detection `nomo setup` runs (file checks and program lookups, no process).
/// Read only as the menu opens and after an action, never on a doorbell ring (hook events ring all day).
pub fn read_found() -> PerAgent<Found> {
    let ctx = Ctx::new(Out::new(true));
    ALL.map(|agent| Found {
        detected: ctx.detect(agent),
        installed: ctx.installed(agent).yes(),
    })
}

/// The rows for the menu, `running`: the agents a run from here is setting up now.
pub fn read_rows(paths: &StatePaths, running: &PerAgent<bool>) -> Rows {
    rows(&read_found(), &read_failed(paths), running)
}

pub fn rows(
    found: &PerAgent<Found>,
    failed: &PerAgent<Option<Failed>>,
    running: &PerAgent<bool>,
) -> Rows {
    let mut rows = [None; ALL.len()];
    for ((((row, agent), found), failed), running) in
        rows.iter_mut().zip(ALL).zip(found).zip(failed).zip(running)
    {
        *row = state(agent, *found, *failed, *running);
    }
    rows
}

/// The word after an agent's id in the failure list when Git is what it needs (`claude needs-git`).
const NEEDS_GIT: &str = "needs-git";

/// The agents whose last run from here failed ([`StatePaths::agents_failed`]), one line each: the id, then
/// ` needs-git` when that was why. A missing or unreadable file lists none. A state file: only known ids count
/// (a version before NOM-400 reads a `needs-git` line as not failed: "not set up", which is still true).
pub fn read_failed(paths: &StatePaths) -> PerAgent<Option<Failed>> {
    let text = fsx::read_limited(&paths.agents_failed(), 256).unwrap_or_default();
    ALL.map(|agent| {
        text.lines().find_map(|l| match l.trim().split_once(' ') {
            None if l.trim() == agent.id() => Some(Failed::Plain),
            Some((id, NEEDS_GIT)) if id == agent.id() => Some(Failed::NeedsGit),
            _ => None,
        })
    })
}

/// What one setup run did for one agent, as the menu needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    SetUp,
    Failed(Failed),
    /// Skipped, unsupported: the failure list keeps what it said.
    Other,
}

/// One `nomo setup --json` result line ([`crate::setup::flow`]'s header): the agent, what happened, and the
/// error to trace. `None` for a line that is not an agent's result (Nomo's own Windows row, anything else).
pub fn parse_result(line: &str) -> Option<(AgentId, Outcome, Option<String>)> {
    #[derive(serde::Deserialize)]
    struct Row {
        agent: String,
        action: String,
        error: Option<String>,
        needs: Option<String>,
    }
    let row: Row = serde_json::from_str(line).ok()?;
    let agent = AgentId::from_id(&row.agent)?;
    let outcome = match row.action.as_str() {
        "installed" | "updated" | "already-installed" => Outcome::SetUp,
        "failed" if row.needs.as_deref() == Some("git") => Outcome::Failed(Failed::NeedsGit),
        "failed" => Outcome::Failed(Failed::Plain),
        _ => Outcome::Other,
    };
    Some((agent, outcome, row.error))
}

/// `failed` after a run's results: a failure adds the agent (with why), a success removes it, the rest leave it.
pub fn after_run(
    mut failed: PerAgent<Option<Failed>>,
    results: &[(AgentId, Outcome)],
) -> PerAgent<Option<Failed>> {
    for &(agent, outcome) in results {
        if let Some(slot) = failed.get_mut(agent.index()) {
            match outcome {
                Outcome::SetUp => *slot = None,
                Outcome::Failed(why) => *slot = Some(why),
                Outcome::Other => {}
            }
        }
    }
    failed
}

/// Save the failure list ([`after_run`]); an empty one removes the file.
///
/// # Errors
///
/// Writing or removing the file failed.
pub fn write_failed(paths: &StatePaths, failed: &PerAgent<Option<Failed>>) -> std::io::Result<()> {
    let mut text = String::new();
    for (agent, why) in ALL.into_iter().zip(failed) {
        let Some(why) = why else {
            continue;
        };
        text.push_str(agent.id());
        if *why == Failed::NeedsGit {
            text.push(' ');
            text.push_str(NEEDS_GIT);
        }
        text.push('\n');
    }
    if text.is_empty() {
        fsx::remove_if_present(&paths.agents_failed());
        return Ok(());
    }
    fsx::atomic_write(
        &paths.agents_failed(),
        text.as_bytes(),
        Some(fsx::MODE_OWNER_ONLY),
    )
}

/// The run a start of Nomo Desktop begins by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    Nothing,
    /// First launch: every detected agent (`--yes`), and the pairing page when not paired.
    FirstLaunch,
    /// The first start of a newer version (or of another build of this one) for someone who already set Nomo up:
    /// only the agents set up now, so
    /// `~/.nomo` follows the app's plugin copy (Windows: the one built into the engine, which every update path
    /// swaps with the engine, NOM-378). An agent the user removed Nomo from is not set up, so it is never put back.
    Refresh(PerAgent<bool>),
}

/// What this start runs. `marker`: the version and build that last set up agents
/// ([`StatePaths::desktop_setup`], written by every `nomo setup` install, this app's own runs included); `set_up`:
/// the agents set up now.
///
/// No marker is a first launch only when no agent is set up: someone who set Nomo up before 2.5.8 (no marker
/// then) is an existing user, whose set-up agents are refreshed and nothing else is added. A refresh needs the
/// marker OLDER than `version` (`version_outranks`), or this version from another build: a newer one
/// (`npx nomo-ai@newer`) is never downgraded, and one that does not parse is left alone. The build is there for an
/// upgrade that keeps the version (a test round's rebuilds, 2.5.8 on the owner's PC): `~/.nomo` stayed on the old
/// build's copy while Nomo Desktop ran the new one. A marker from before builds were recorded counts as another
/// build, so it is refreshed once.
pub fn at_start(
    marker: Option<&str>,
    version: &str,
    build: &str,
    set_up: &PerAgent<bool>,
) -> Start {
    let any = set_up.iter().any(|s| *s);
    match marker {
        None if any => Start::Refresh(*set_up),
        None => Start::FirstLaunch,
        Some(marker) if any && set_up_before(marker, version, build) => Start::Refresh(*set_up),
        Some(_) => Start::Nothing,
    }
}

/// Did `marker` (`<version> <build>`, or a bare version from before 2.5.8's builds were recorded) come from an older
/// version, or from another build of `version`?
fn set_up_before(marker: &str, version: &str, build: &str) -> bool {
    let mut words = marker.split_whitespace();
    match words.next() {
        Some(set_by) if set_by == version => words.next() != Some(build),
        set_by => version_outranks(version, set_by),
    }
}

/// Record that `version`, this build, set up agents ([`StatePaths::desktop_setup`], `<version> <build>`): `nomo
/// setup` before any leg, and Nomo Desktop before any run it starts by itself, so a start that could not run
/// setup never opens the pairing page again at the next start.
///
/// # Errors
///
/// Writing the file failed.
pub fn write_marker(paths: &StatePaths, version: &str) -> std::io::Result<()> {
    fsx::atomic_write(
        &paths.desktop_setup(),
        format!("{version} {BUILD_STAMP}").as_bytes(),
        Some(fsx::MODE_OWNER_ONLY),
    )
}

/// The marker's version; `None` when there is none (or it cannot be read: a first launch then sets up the
/// detected agents, which keeps every install that is already there).
pub fn read_marker(paths: &StatePaths) -> Option<String> {
    let text = fsx::read_limited(&paths.desktop_setup(), 64).ok()?;
    let version = text.trim();
    (!version.is_empty()).then(|| version.to_owned())
}

/// Which agents one run sets up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// Every detected agent (`--yes`).
    Detected,
    Only(PerAgent<bool>),
}

/// The agents a run of `which` shows as "setting up…": the detected ones Nomo can set up here, or the named.
pub fn running(which: Which, found: &PerAgent<Found>) -> PerAgent<bool> {
    match which {
        Which::Detected => {
            let mut running = [false; ALL.len()];
            for ((flag, agent), found) in running.iter_mut().zip(ALL).zip(found) {
                *flag = found.detected && on_this_os(agent);
            }
            running
        }
        Which::Only(agents) => agents,
    }
}

/// `nomo setup`'s command line for `which`: machine-readable, never asks or pairs, never Nomo itself on
/// Windows (`--agents-only`), filled from the app's own plugin copy: on Windows the one built into the engine
/// (`--from-engine`, NOM-378), on macOS the bundle's when it has one (`from`, [`plugin_copy`]).
pub fn setup_args(which: Which, from: Option<&str>) -> Vec<&str> {
    let mut args = vec!["setup", "--json", "--agents-only"];
    match which {
        Which::Detected => args.push("--yes"),
        Which::Only(agents) => args.extend(
            ALL.into_iter()
                .zip(agents)
                .filter(|(_, named)| *named)
                .map(|(agent, _)| flag(agent)),
        ),
    }
    if cfg!(windows) {
        args.push("--from-engine");
    } else if let Some(from) = from {
        args.extend(["--from", from]);
    }
    args
}

const fn flag(agent: AgentId) -> &'static str {
    match agent {
        AgentId::Claude => "--claude",
        AgentId::Codex => "--codex",
        AgentId::OpenCode => "--opencode",
        AgentId::Cursor => "--cursor",
        AgentId::Antigravity => "--antigravity",
        AgentId::Devin => "--devin",
    }
}

/// macOS: the app's own plugin copy, beside the engine it runs (`engine`): `Nomo Desktop.app/Contents/Resources/plugin`
/// (engine in `Contents/MacOS`); only a whole one (its `.claude-plugin/plugin.json` there). `None` outside an app
/// (a developer build): setup then fetches the plugin as `npx nomo-ai` does. Windows has no folder: the engine
/// carries the copy ([`setup_args`]).
pub fn plugin_copy(engine: &Path) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let copy = engine.parent()?.parent()?.join("Resources").join("plugin");
    copy.join(".claude-plugin")
        .join("plugin.json")
        .is_file()
        .then_some(copy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    const NONE: PerAgent<bool> = [false; ALL.len()];

    fn only(agents: &[AgentId]) -> PerAgent<bool> {
        ALL.map(|a| agents.contains(&a))
    }

    fn failing(agents: &[(AgentId, Failed)]) -> PerAgent<Option<Failed>> {
        ALL.map(|a| agents.iter().find(|(f, _)| *f == a).map(|(_, why)| *why))
    }

    #[test]
    fn a_row_shows_live_state_first_and_hides_agents_not_here() {
        let here = Found {
            detected: true,
            installed: false,
        };
        let set_up = Found {
            detected: true,
            installed: true,
        };
        let claude = AgentId::Claude;
        let plain = Some(Failed::Plain);
        let git = Some(Failed::NeedsGit);
        assert_eq!(state(claude, Found::default(), plain, true), None);
        assert_eq!(state(claude, here, None, false), Some(State::NotSetUp));
        assert_eq!(state(claude, here, plain, false), Some(State::Failed));
        assert_eq!(state(claude, here, git, false), Some(State::NeedsGit));
        assert_eq!(state(claude, here, git, true), Some(State::SettingUp));
        assert_eq!(
            state(claude, set_up, git, false),
            Some(State::SetUp),
            "set up since the failure"
        );
        // Set up, though its program is gone from this computer: still listed.
        let gone = Found {
            detected: false,
            installed: true,
        };
        assert_eq!(state(claude, gone, None, false), Some(State::SetUp));
        let cursor = state(AgentId::Cursor, here, None, true);
        if cfg!(windows) {
            assert_eq!(cursor, Some(State::NotOnThisOs));
        } else {
            assert_eq!(cursor, Some(State::SettingUp));
        }
    }

    #[test]
    fn the_first_launch_runs_once_and_an_update_refreshes_only_what_is_set_up() {
        let set_up = only(&[AgentId::Claude, AgentId::Cursor]);
        assert_eq!(at_start(None, "2.5.8", "b", &NONE), Start::FirstLaunch);
        assert_eq!(
            at_start(Some("2.5.8 b"), "2.5.8", "b", &set_up),
            Start::Nothing
        );
        assert_eq!(
            at_start(Some("2.5.8 b"), "2.5.8", "b", &NONE),
            Start::Nothing
        );
        assert_eq!(
            at_start(Some("2.5.7 b"), "2.5.8", "b", &set_up),
            Start::Refresh(set_up)
        );
        assert_eq!(
            at_start(Some("2.5.7"), "2.5.8", "b", &NONE),
            Start::Nothing,
            "nothing set up, nothing to refresh"
        );
    }

    /// An upgrade that keeps the version (2.5.8 on the owner's PC: build 1fd9ad1, then s42dr) refreshes `~/.nomo`
    /// once, a marker from before builds were recorded included; the run's own marker then stops it.
    #[test]
    fn another_build_of_this_version_refreshes_once() {
        let set_up = only(&[AgentId::Claude, AgentId::OpenCode]);
        for marker in ["2.5.8 1fd9ad1", "2.5.8"] {
            assert_eq!(
                at_start(Some(marker), "2.5.8", "s42dr", &set_up),
                Start::Refresh(set_up),
                "{marker}"
            );
        }
        assert_eq!(
            at_start(Some("2.5.8 s42dr"), "2.5.8", "s42dr", &set_up),
            Start::Nothing
        );
        assert_eq!(
            at_start(Some("2.5.9 old"), "2.5.8", "s42dr", &set_up),
            Start::Nothing,
            "a newer version is never downgraded, whatever its build"
        );
    }

    /// A marker from a newer `npx nomo-ai` (or one that does not parse) is never refreshed over.
    #[test]
    fn a_newer_marker_is_never_downgraded() {
        let set_up = only(&[AgentId::Claude]);
        for marker in ["2.5.9", "2.10.0", "3", "not-a-version"] {
            assert_eq!(
                at_start(Some(marker), "2.5.8", "b", &set_up),
                Start::Nothing,
                "{marker}"
            );
        }
        assert_eq!(
            at_start(Some("2.5.10 a"), "2.6.0", "b", &set_up),
            Start::Refresh(set_up)
        );
    }

    /// Set up before 2.5.8 wrote a marker: an existing user. Only the agents still set up are refreshed (never
    /// `--yes`), so the one they removed (Codex here, still detected) is not put back.
    #[test]
    fn no_marker_with_an_agent_set_up_is_an_existing_user_not_a_first_launch() {
        let set_up = only(&[AgentId::Claude]);
        let start = at_start(None, "2.5.8", "b", &set_up);
        assert_eq!(start, Start::Refresh(set_up));
        let Start::Refresh(agents) = start else {
            panic!("an existing user is refreshed");
        };
        assert_eq!(
            setup_args(Which::Only(agents), None),
            filled(vec!["setup", "--json", "--agents-only", "--claude"], None)
        );
    }

    /// Codex had Nomo removed by the user: an update names only the agents still set up.
    #[test]
    fn an_update_never_puts_back_an_agent_the_user_removed() {
        let set_up = only(&[AgentId::Claude, AgentId::OpenCode]);
        let Start::Refresh(agents) = at_start(Some("2.5.7"), "2.5.8", "b", &set_up) else {
            panic!("an update with agents set up refreshes them");
        };
        assert_eq!(
            setup_args(Which::Only(agents), Some("/App/plugin")),
            filled(
                vec!["setup", "--json", "--agents-only", "--claude", "--opencode"],
                Some("/App/plugin")
            )
        );
    }

    /// What every run's line ends with (`filled`): on Windows the copy built into the engine, whatever folder
    /// there is (NOM-378: a folder beside the exes would go stale at the next self-update); on macOS the app
    /// bundle's copy when there is one.
    fn filled<'a>(mut args: Vec<&'a str>, from: Option<&'a str>) -> Vec<&'a str> {
        if cfg!(windows) {
            args.push("--from-engine");
        } else if let Some(from) = from {
            args.extend(["--from", from]);
        }
        args
    }

    #[test]
    fn windows_fills_from_the_engine_and_macos_from_the_bundle() {
        let line = setup_args(Which::Detected, Some("/App/plugin"));
        let tail = line.get(4..).unwrap_or_default();
        if cfg!(windows) {
            assert_eq!(tail, ["--from-engine"]);
        } else {
            assert_eq!(tail, ["--from", "/App/plugin"]);
        }
    }

    #[test]
    fn every_run_is_machine_readable_and_leaves_nomo_itself_alone() {
        assert_eq!(
            setup_args(Which::Detected, None),
            filled(vec!["setup", "--json", "--agents-only", "--yes"], None)
        );
        assert_eq!(
            setup_args(Which::Only(only(&[AgentId::Devin])), None),
            filled(vec!["setup", "--json", "--agents-only", "--devin"], None)
        );
    }

    #[test]
    fn a_run_of_every_detected_agent_shows_those_nomo_can_set_up_here() {
        let mut found = [Found::default(); ALL.len()];
        for agent in [AgentId::Claude, AgentId::Cursor] {
            if let Some(f) = found.get_mut(agent.index()) {
                f.detected = true;
            }
        }
        let want = if cfg!(windows) {
            only(&[AgentId::Claude])
        } else {
            only(&[AgentId::Claude, AgentId::Cursor])
        };
        assert_eq!(running(Which::Detected, &found), want);
        let devin = only(&[AgentId::Devin]);
        assert_eq!(running(Which::Only(devin), &found), devin);
    }

    #[test]
    fn results_parse_from_setup_json_and_keep_the_failure_list() {
        assert_eq!(
            parse_result(r#"{"agent":"cursor","ok":true,"action":"installed"}"#),
            Some((AgentId::Cursor, Outcome::SetUp, None))
        );
        assert_eq!(
            parse_result(
                r#"{"agent":"claude","ok":true,"action":"already-installed","update":"claude plugin update nomo-cc@nomo"}"#
            ),
            Some((AgentId::Claude, Outcome::SetUp, None))
        );
        assert_eq!(
            parse_result(
                r#"{"agent":"codex","ok":false,"action":"failed","error":"boom","hint":"h"}"#
            ),
            Some((
                AgentId::Codex,
                Outcome::Failed(Failed::Plain),
                Some("boom".to_owned())
            ))
        );
        assert_eq!(
            parse_result(
                r#"{"agent":"claude","ok":false,"action":"failed","error":"no git","hint":"h","needs":"git"}"#
            ),
            Some((
                AgentId::Claude,
                Outcome::Failed(Failed::NeedsGit),
                Some("no git".to_owned())
            ))
        );
        assert_eq!(
            parse_result(r#"{"agent":"devin","ok":true,"action":"skipped","reason":"r"}"#),
            Some((AgentId::Devin, Outcome::Other, None))
        );
        assert_eq!(
            parse_result(r#"{"agent":"nomo","ok":true,"action":"installed"}"#),
            None
        );
        assert_eq!(parse_result("not json"), None);

        let failed = after_run(
            failing(&[
                (AgentId::Claude, Failed::NeedsGit),
                (AgentId::Cursor, Failed::Plain),
                (AgentId::Devin, Failed::Plain),
            ]),
            &[
                (AgentId::Claude, Outcome::Failed(Failed::Plain)),
                (AgentId::Cursor, Outcome::SetUp),
                (AgentId::Codex, Outcome::Failed(Failed::NeedsGit)),
                (AgentId::Devin, Outcome::Other),
            ],
        );
        assert_eq!(
            failed,
            failing(&[
                (AgentId::Claude, Failed::Plain),
                (AgentId::Codex, Failed::NeedsGit),
                (AgentId::Devin, Failed::Plain),
            ])
        );
    }

    #[test]
    fn the_failure_list_and_the_marker_round_trip_through_the_state_folder() {
        let dir = TestDir::new("desktop-agents");
        let paths = StatePaths::at(dir.path());
        assert_eq!(read_failed(&paths), [None; ALL.len()]);
        assert_eq!(read_marker(&paths), None);
        let failed = failing(&[
            (AgentId::Claude, Failed::NeedsGit),
            (AgentId::Codex, Failed::Plain),
            (AgentId::OpenCode, Failed::Plain),
        ]);
        write_failed(&paths, &failed).unwrap();
        assert_eq!(read_failed(&paths), failed);
        assert_eq!(
            std::fs::read_to_string(paths.agents_failed()).unwrap(),
            "claude needs-git\ncodex\nopencode\n",
            "a version before NOM-400 still reads the plain lines"
        );
        write_failed(&paths, &[None; ALL.len()]).unwrap();
        assert!(!paths.agents_failed().exists(), "an empty list is no file");
        write_marker(&paths, "2.5.8").unwrap();
        assert_eq!(read_marker(&paths), Some(format!("2.5.8 {BUILD_STAMP}")));
    }

    /// macOS: the bundle's copy, once whole. Elsewhere none, even with a `plugin` folder beside the engine (an
    /// installer before NOM-378 left `{app}\plugin`): Windows fills from the engine's own copy.
    #[test]
    fn the_plugin_copy_is_the_apps_own_or_none() {
        let dir = TestDir::new("desktop-plugin-copy");
        let mac = cfg!(target_os = "macos");
        let (exe_dir, copy) = if mac {
            (
                dir.path().join("Nomo Desktop.app/Contents/MacOS"),
                dir.path()
                    .join("Nomo Desktop.app/Contents/Resources/plugin"),
            )
        } else {
            (
                dir.path().join("Nomo Desktop"),
                dir.path().join("Nomo Desktop/plugin"),
            )
        };
        let engine = exe_dir.join("nomo");
        assert_eq!(plugin_copy(&engine), None, "a developer build has none");
        std::fs::create_dir_all(copy.join(".claude-plugin")).unwrap();
        assert_eq!(plugin_copy(&engine), None, "not whole yet: no plugin.json");
        std::fs::write(copy.join(".claude-plugin/plugin.json"), "{}").unwrap();
        assert_eq!(plugin_copy(&engine), mac.then_some(copy));
    }
}
