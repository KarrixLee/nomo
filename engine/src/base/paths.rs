//! `CC_DIR`, every state file's name, the agents' config homes, and Node's `path` rules for the path
//! strings that end up inside records (today: `core/shared.ts` paths, `stateFilePaths`, `codexHome`…).
//!
//! The environment is passed in as a lookup function instead of being read here, so tests never need
//! `std::env::set_var` (which edition 2024 rightly makes `unsafe`), and so an entry reads each variable
//! once at start-up.

use std::path::{Path, PathBuf};

use crate::agents::Agent;
use crate::base::fsx;

/// How this module reads the environment: `Some` only for a set, valid-UTF-8 variable. Production passes
/// [`process_env`]; tests pass a closure over a fixed map.
pub trait EnvLookup: Fn(&str) -> Option<String> {}
impl<F: Fn(&str) -> Option<String>> EnvLookup for F {}

/// The real process environment (`process.env.X`). A value that is not valid UTF-8 reads as unset, and so
/// does a test seam ([`is_test_seam`]) outside a developer's build ([`SEAMS_HONOURED`]). The engine's ONE
/// reader of the environment: clippy.toml bans `std::env::var` and its siblings everywhere else, so no seam
/// can skip the gate (NOM-388).
#[expect(
    clippy::disallowed_methods,
    reason = "the one place the engine reads the environment, behind the seam gate"
)]
pub fn process_env(name: &str) -> Option<String> {
    seam_gated(&|n: &str| std::env::var(n).ok(), name, SEAMS_HONOURED)
}

/// Whether this build honours the test seams: a developer's build (`DEV_BUILD`, from `NOMO_DEV_BUILD`; the
/// spec suite's engines) and the unit tests. A release build reads every seam as unset, so a stray variable
/// (a developer's shell profile) cannot move a user's clock, platform, uid or process view, or stall a gate.
pub(crate) const SEAMS_HONOURED: bool = crate::hook::shim_upkeep::DEV_BUILD || cfg!(test);

/// A test seam's name: `NOMO_TEST_*`, `NOMO_*_TEST_*` (`NOMO_CURSOR_INSTALL_TEST_GATE`) or one of
/// [`UNNAMED_SEAMS`], in any case, as Windows matches names.
pub fn is_test_seam(name: &str) -> bool {
    let bytes = name.as_bytes();
    (bytes
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"NOMO_"))
        && bytes.windows(6).any(|w| w.eq_ignore_ascii_case(b"_TEST_")))
        || UNNAMED_SEAMS.iter().any(|s| s.eq_ignore_ascii_case(name))
}

/// The test seams named before the `TEST` rule (NOM-389). Only the spec suite, the engine's tests, the
/// upgrade test and the staging rig set them, all on a developer's build; no install, launcher or document
/// for users does. Not here, and so honoured in a release: `NOMO_CC_DIR` (the shell launchers read it too,
/// and the engine refuses one outside the user's folder), the per-hook markers our own scripts set
/// (`NOMO_HOOK_PPID`, `NOMO_AGY_SYNC`, `NOMO_AI_*`) and the user's settings (`NOMO_DISABLE_AUTOUPDATE`,
/// `NOMO_ALLOW_ELEVATED`).
pub const UNNAMED_SEAMS: [&str; 15] = [
    // base/seams.rs: timings (`NOMO_POLL_MS=0` would spin the helper), services, the outbox, the helper spawn
    "NOMO_POLL_MS",
    "NOMO_IDLE_GRACE_MS",
    "NOMO_HOLD_POLL_MS",
    "NOMO_TIME_SCALE",
    "NOMO_NO_SERVICES",
    "NOMO_CODEX_REQUIREMENTS_PATH",
    "NOMO_SKIP_WATCHDOG",
    "NOMO_OUTBOX",
    "NOMO_NOTIFY_DEFER_MS",
    // read elsewhere
    "NOMO_APPROVE_ENTRY_CAP_MS",
    "NOMO_APPROVE_HOLD_DEADLINE_MS",
    "NOMO_DEVIN_CONFIG",
    // The relay `nomo pair` pairs with: a stray shell profile must not pair a user's computer with another
    // server (plain `http` included). Staging is tested with a developer's build.
    "NOMO_WORKER_URL",
    "NOMO_NO_OPEN",
    "NOMO_DEV_UPKEEP",
];

/// `env(name)`, except a test seam when `seams` is off: [`process_env`]'s gate, apart so a test can run it as
/// a release build does.
fn seam_gated(env: &impl EnvLookup, name: &str, seams: bool) -> Option<String> {
    if seams || !is_test_seam(name) {
        env(name)
    } else {
        None
    }
}

/// `${process.env.HOME}`, byte for byte: an unset HOME interpolates as the literal text `undefined`.
/// Copied, not fixed (plan rule 7): it is what every TypeScript path did, so a Rust engine that "fixed"
/// it would look for the pairing somewhere else than the hook that wrote it. Candidate for plan 5.6.
#[cfg(unix)]
pub fn home_text(env: &impl EnvLookup) -> String {
    env("HOME").unwrap_or_else(|| "undefined".to_owned())
}

/// Windows: the user's profile folder, `USERPROFILE` (what `std::env::home_dir` reads), never `HOME`. Git Bash
/// sets HOME and cmd or PowerShell do not, so a hook started from either shell finds the same state folder
/// (NOM-319); Git Bash's own `$HOME` is that same profile folder, so its `~/.config/cc-status` is ours too.
/// Unset or empty: the literal `undefined`, as on Unix.
#[cfg(windows)]
pub fn home_text(env: &impl EnvLookup) -> String {
    non_empty(env, "USERPROFILE").unwrap_or_else(|| "undefined".to_owned())
}

/// `$HOME/.config/cc-status`; on Windows written with the platform's separator
/// (`C:\Users\me\.config\cc-status`).
fn default_state_root(env: &impl EnvLookup) -> String {
    let home = home_text(env);
    if cfg!(windows) {
        format!(r"{home}\.config\cc-status")
    } else {
        format!("{home}/.config/cc-status")
    }
}

/// `env && env.length > 0 ? env : fallback`.
fn non_empty(env: &impl EnvLookup, name: &str) -> Option<String> {
    env(name).filter(|v| !v.is_empty())
}

/// Why the state folder must not be used ([`StatePaths::guard`]): `"<folder>:<problem>"`, named like the
/// outbox guard's (`state:owner`, `sessions:link`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{folder}:{}", problem.as_str())]
pub struct StateProblem {
    pub folder: &'static str,
    pub problem: fsx::DirProblem,
}

/// A state folder the guard found WRITABLE by other users and tightened (plan D98): `folder` as in
/// [`StateProblem`], `from` its old mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenedFolder {
    pub folder: &'static str,
    pub from: u32,
}

/// The state root and every file under it: the ONE place their names live (`stateFilePaths`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatePaths {
    root: PathBuf,
}

impl StatePaths {
    /// `CC_DIR = $NOMO_CC_DIR || $HOME/.config/cc-status` (an empty `NOMO_CC_DIR` falls back; no XDG).
    ///
    /// Trailing slashes are stripped here, once (NOM-266): `lstat("/x/cc/")` resolves a link at `/x/cc`, so
    /// `NOMO_CC_DIR=/x/cc/` would walk the guard's link check straight through a linked state folder. `run.sh`
    /// strips them the same way.
    pub fn from_env(env: &impl EnvLookup) -> Self {
        let mut root = non_empty(env, "NOMO_CC_DIR").unwrap_or_else(|| default_state_root(env));
        // `/` on Unix; a backslash or `/` on Windows.
        while root.len() > 1 && root.ends_with(std::path::is_separator) {
            root.pop();
        }
        Self {
            root: PathBuf::from(root),
        }
    }

    /// The same root made absolute against the current directory (a relative `NOMO_CC_DIR`), for a process
    /// about to leave that directory. An absolute root, or an unreadable cwd, is kept as is.
    #[must_use]
    pub fn anchored(self) -> Self {
        if self.root.is_absolute() {
            return self;
        }
        match std::env::current_dir() {
            Ok(cwd) => Self {
                root: cwd.join(self.root),
            },
            Err(_) => self,
        }
    }

    /// A state root given directly (tests, and code that already holds a root).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// THE STATE-FOLDER GUARD (plan D93, D94), which `cli::run` applies once before any entry reads or
    /// writes here: the root, then `sessions/`, `sessions-waiting/` and `cursor-ignored/`, must each be a real folder (never a
    /// link) owned by `uid`, and a folder of ours that other users can enter is tightened to 0700 first
    /// ([`fsx::secure_own_dir`]). Root first: once it is 0700 nobody but its owner (and root) can reach, let
    /// alone swap, anything below it. Absent folders pass (they are created 0700, plan D88). `outbox/` and
    /// `outbox-locks/` keep their own guard, [`crate::outbox::route::outbox_dir_problem`], whose answer
    /// to a problem is a direct upload rather than no service.
    ///
    /// With this guard passed, every open below the root refuses a link at its last component (the state
    /// reads, the trace appends, `O_EXCL` temps, renames over a link), so no read or write the engine makes
    /// here can be steered through a link.
    ///
    /// Windows (no uid, no modes): the root must first lie inside the user's profile folder with no junction
    /// or other reparse point on the way ([`fsx::profile_problem`]); then each folder must be a real folder,
    /// never a link or junction. Nothing is tightened (the Windows privacy rule in base/fsx.rs).
    ///
    /// # Errors
    ///
    /// The first folder that fails, and why.
    pub fn guard(&self, uid: u32) -> Result<Vec<OpenedFolder>, StateProblem> {
        let mut opened = Vec::new();
        let mut check = |folder: &'static str, path: &Path| match fsx::secure_own_dir(path, uid) {
            // Writable by others before the tighten (D98): what is inside may not be ours.
            Ok(fsx::DirCheck::Tightened { from }) if from & 0o022 != 0 => {
                opened.push(OpenedFolder { folder, from });
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(problem) => Err(StateProblem { folder, problem }),
        };
        // A relative root names a folder in the cwd: a hook's is the agent's project (F6). Testing-only
        // (`NOMO_CC_DIR`), and never a reason to trust a folder a repository could ship.
        if !self.root.is_absolute() {
            return Err(StateProblem {
                folder: "state",
                problem: fsx::DirProblem::Relative,
            });
        }
        // The profile is the OS's answer: `USERPROFILE`, which `default_state_root` reads too, else the
        // account's own profile folder.
        #[cfg(windows)]
        if let Some(problem) = std::env::home_dir()
            .map_or(Some(fsx::DirProblem::OutsideProfile), |profile| {
                fsx::profile_problem(&self.root, &profile)
            })
        {
            return Err(StateProblem {
                folder: "state",
                problem,
            });
        }
        check("state", &self.root)?;
        check("sessions", &self.sessions_dir())?;
        check("sessions-waiting", &self.sessions_waiting_dir())?;
        check("cursor-ignored", &self.cursor_ignored_dir())?;
        Ok(opened)
    }

    /// The folders the guard just found writable by other users and tightened (plan D98): one
    /// `{event:"state-guard",result:"tightened",folder,from}` trace line each, and the `folder-was-open`
    /// record `status-cmd` turns into a plain warning (a new pairing deletes it). Nothing when `opened` is
    /// empty. Best-effort, like every write here. The caller reinstalls the hook shim.
    pub fn record_opened(&self, now: crate::base::clock::UnixMillis, opened: &[OpenedFolder]) {
        #[derive(serde::Serialize)]
        struct Tightened<'a> {
            event: &'static str,
            result: &'static str,
            folder: &'a str,
            from: &'a str,
        }
        if opened.is_empty() {
            return;
        }
        let trace = crate::base::trace::TraceFile::new(self.session_trace());
        let mut record = String::new();
        for o in opened {
            let from = format!("{:04o}", o.from);
            record.push_str(o.folder);
            record.push(' ');
            record.push_str(&from);
            record.push('\n');
            trace.write(
                now,
                &Tightened {
                    event: "state-guard",
                    result: "tightened",
                    folder: o.folder,
                    from: &from,
                },
            );
        }
        let _ = fsx::atomic_write(
            &self.folder_was_open(),
            record.as_bytes(),
            Some(fsx::MODE_OWNER_ONLY),
        );
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn config(&self) -> PathBuf {
        self.file("config.json")
    }
    pub fn sessions_dir(&self) -> PathBuf {
        self.file("sessions")
    }

    /// The rows of an agent the phone's app cannot draw yet (`agents/app_gate.rs`), in the form of `sessions/`.
    pub fn sessions_waiting_dir(&self) -> PathBuf {
        self.root.join("sessions-waiting")
    }
    pub fn session_trace(&self) -> PathBuf {
        self.file("session-trace.log")
    }
    pub fn permission_trace(&self) -> PathBuf {
        self.file("permission-trace.log")
    }
    pub fn watchdog_pid(&self) -> PathBuf {
        self.file("watchdog.pid")
    }
    pub fn last_send(&self) -> PathBuf {
        self.file("last-send")
    }
    pub fn send_fail(&self) -> PathBuf {
        self.file("last-send-fail")
    }
    pub fn gone_strikes(&self) -> PathBuf {
        self.file("gone-strikes")
    }
    pub fn no_hold(&self) -> PathBuf {
        self.file("no-hold")
    }
    pub fn free_mode(&self) -> PathBuf {
        self.file("free-mode")
    }
    pub fn pending_stash(&self) -> PathBuf {
        self.file("pending-event.json")
    }
    pub fn pair_html(&self) -> PathBuf {
        self.file("pair.html")
    }
    pub fn short_command(&self) -> PathBuf {
        self.file("short-command")
    }
    /// The outbox kill switch (zero-byte flag; `outbox.ts` `killSwitch`).
    pub fn no_outbox(&self) -> PathBuf {
        self.file("no-outbox")
    }
    pub fn outbox_dir(&self) -> PathBuf {
        self.file("outbox")
    }
    pub fn outbox_locks_dir(&self) -> PathBuf {
        self.file("outbox-locks")
    }
    pub fn outbox_fallbacks(&self) -> PathBuf {
        self.file("outbox-fallbacks")
    }
    pub fn outbox_stuck(&self) -> PathBuf {
        self.file("outbox-stuck")
    }
    /// The phone-command replay set (plan D85).
    /// The record that the state folder was open to other users until the guard tightened it (plan D98):
    /// one `<folder> <old mode>` line each. `status-cmd` reads it; a new pairing deletes it.
    pub fn folder_was_open(&self) -> PathBuf {
        self.file("folder-was-open")
    }
    /// Which newer agents the paired iPhone app said it can draw (`agents/app_gate.rs`).
    pub fn app_agents(&self) -> PathBuf {
        self.file("app-agents.json")
    }
    pub fn command_nonces(&self) -> PathBuf {
        self.file("command-nonces.json")
    }
    pub fn lan_json(&self) -> PathBuf {
        self.file("lan.json")
    }
    pub fn activity_days(&self) -> PathBuf {
        self.file("activity-days.json")
    }
    pub fn activity_cursor(&self) -> PathBuf {
        self.file("activity-cursor.json")
    }
    pub fn machine_id(&self) -> PathBuf {
        self.file("machine-id")
    }
    /// The usage collector's cadence, last reading and last upload (NOM-307).
    pub fn usage_state(&self) -> PathBuf {
        self.file("usage-state.json")
    }
    /// The usage collector's opt-out (zero-byte flag): while it exists nothing is read or uploaded.
    pub fn no_usage(&self) -> PathBuf {
        self.file("no-usage")
    }
    /// The private (0700) folder a usage read's child runs in, as its `TMPDIR` and working folder; emptied
    /// before every read.
    pub fn usage_tmp(&self) -> PathBuf {
        self.file("usage-tmp")
    }
    /// Nomo Desktop's lock (NOM-338): held exclusively for the companion's whole life and let go by the OS
    /// however it ends, so "a companion is running" is one `try_lock_shared` away, crash included.
    pub fn companion_lock(&self) -> PathBuf {
        self.file("companion.lock")
    }
    /// Nomo Desktop's pidfile, in the helper's frozen format (`<pid> <version> <build>`): which companion
    /// holds the lock, for `status` and for a newer companion's takeover.
    pub fn companion_pid(&self) -> PathBuf {
        self.file("companion.pid")
    }
    /// Windows (NOM-328): asks the Nomo Desktop it names (pid and start time) to quit, as SIGTERM does on Unix
    /// (`helper::ownership::StopRequest`).
    pub fn companion_stop(&self) -> PathBuf {
        self.file("companion.stop")
    }
    /// Held exclusively by `reset` while it runs (NOM-338): Nomo Desktop takes it shared before it starts a
    /// helper, so it never starts one in the middle of a reset that is clearing what that helper would send.
    pub fn reset_lock(&self) -> PathBuf {
        self.file("reset.lock")
    }
    /// The start-at-login opt-out (zero-byte flag), the user's choice: while it exists Nomo Desktop never
    /// adds its login item. In the state folder, so it survives every update.
    pub fn no_login_item(&self) -> PathBuf {
        self.file("no-login-item")
    }
    /// The automatic-update opt-out (zero-byte flag, `nomo update --off`, NOM-368): while it exists Nomo
    /// Desktop's scheduler starts no check. `nomo update` run by hand still checks.
    pub fn no_auto_update(&self) -> PathBuf {
        self.file("no-auto-update")
    }
    /// The login item Nomo Desktop added, and what the OS said about it at the companion's last look
    /// (`on`, `needs-approval` or `turned-off`). Absent: Nomo has not added one (or removed it itself).
    pub fn login_item(&self) -> PathBuf {
        self.file("login-item")
    }
    /// Windows: Task Manager's "off" switch for Nomo Desktop (its `StartupApproved\Run` bytes, as hex), saved by
    /// `uninstall` so a reinstall lists the item switched off exactly as the user left it. Gone once put back.
    pub fn login_item_switch(&self) -> PathBuf {
        self.file("login-item-switch")
    }
    /// The version whose `nomo setup` last set up agents (NOM-341): written by every agent install (not a dry
    /// run, not an uninstall), so Nomo Desktop's first launch sets up agents only when nobody has yet.
    pub fn desktop_setup(&self) -> PathBuf {
        self.file("desktop-setup")
    }
    /// The first-launch bubble by the icon was shown (NOM-398; the version that showed it): never again.
    pub fn icon_bubble(&self) -> PathBuf {
        self.file("icon-bubble")
    }
    /// The agents whose last setup from Nomo Desktop failed (one id per line, NOM-341), until a later run sets
    /// them up: only for the menu's "couldn't set up". The reasons are in the session trace.
    pub fn agents_failed(&self) -> PathBuf {
        self.file("agents-failed")
    }
    /// Windows: Nomo Desktop's tray glyph `tray-<state>.ico` (`connected`, `disconnected`), a copy of the one
    /// built into it, written when missing or different (NOM-339): Windows picks the frame for the screen's
    /// scaling only when it loads an icon from a file.
    pub fn tray_glyph(&self, state: &str) -> PathBuf {
        self.file(&format!("tray-{state}.ico"))
    }
    pub fn cursor_ignored_dir(&self) -> PathBuf {
        self.file("cursor-ignored")
    }
    /// The per-agent liveness stamp `last-hook-<agent>` (epoch-ms text, rewritten by every hook run
    /// before the pairing gate, so a hook that never fires leaves no stamp at all).
    pub fn last_hook(&self, agent: Agent) -> PathBuf {
        self.file(&format!("last-hook-{}", agent.as_str()))
    }
}

/// `$CODEX_HOME` when set and non-empty, else `$HOME/.codex` (Codex's own `find_codex_home`).
pub fn codex_home(env: &impl EnvLookup) -> String {
    non_empty(env, "CODEX_HOME").unwrap_or_else(|| format!("{}/.codex", home_text(env)))
}

/// `$XDG_DATA_HOME` when set and non-empty, else `$HOME/.local/share`.
pub fn data_home(env: &impl EnvLookup) -> String {
    non_empty(env, "XDG_DATA_HOME").unwrap_or_else(|| format!("{}/.local/share", home_text(env)))
}

/// `$CURSOR_CONFIG_DIR` when set and non-empty, else `$HOME/.cursor`.
pub fn cursor_home(env: &impl EnvLookup) -> String {
    non_empty(env, "CURSOR_CONFIG_DIR").unwrap_or_else(|| format!("{}/.cursor", home_text(env)))
}

/// Antigravity's global customization dir (holds the `hooks.json` the installer writes).
pub fn antigravity_config_dir(env: &impl EnvLookup) -> String {
    format!("{}/.gemini/config", home_text(env))
}

/// Devin's user config dir (holds the `config.json` whose `hooks` key the installer merges into).
pub fn devin_config_dir(env: &impl EnvLookup) -> String {
    format!("{}/.config/devin", home_text(env))
}

/// Muse Code's user config dir (holds the `settings.json` whose `hooks` key the installer merges into):
/// `$XDG_CONFIG_HOME/muse` when that is set and non-empty, else `<home>/.config/muse` (Windows too).
pub fn muse_config_dir(env: &impl EnvLookup) -> String {
    let base =
        non_empty(env, "XDG_CONFIG_HOME").unwrap_or_else(|| format!("{}/.config", home_text(env)));
    format!("{base}/muse")
}

/// The shared Codex app-server control socket (`codexAppServerSocketPath`).
pub fn codex_app_server_socket(env: &impl EnvLookup) -> String {
    format!(
        "{}/app-server-control/app-server-control.sock",
        codex_home(env)
    )
}

/// The substrings that identify OUR hook inside each agent's own config (what `status` greps for).
pub const CURSOR_HOOK_MARKER: &str = "cursor-status.mjs";
pub const ANTIGRAVITY_HOOK_MARKER: &str = "antigravity-hook.sh";
pub const DEVIN_HOOK_MARKER: &str = "devin-status.mjs";
/// In every line Nomo writes for Muse Code, the Windows one included.
pub const MUSE_HOOK_MARKER: &str = "muse-status";
pub const CODEX_HOOK_MARKER: &str = "codex-status.mjs";

/// Where a GLOBAL OpenCode plugin stub lives, newest name first: `plugins/` is what the installer writes
/// now, `plugin/` what it wrote until 2026-08-19 (OpenCode's discovery glob accepts both, so a machine
/// that never re-ran the installer still has a working stub there).
pub fn opencode_stub_paths(env: &impl EnvLookup) -> [String; 2] {
    let base =
        non_empty(env, "XDG_CONFIG_HOME").unwrap_or_else(|| format!("{}/.config", home_text(env)));
    [
        format!("{base}/opencode/plugins/nomo.js"),
        format!("{base}/opencode/plugin/nomo.js"),
    ]
}

/// What the Windows stub puts before its target (`file:///C:/Users/…/dist/opencode.js`): Node's ESM loader,
/// which OpenCode's Node build imports plugins with, reads `C:/…` as a URL with the scheme `c:` and refuses
/// it, so on Windows the absolute path is written as a file URL (Bun takes either). macOS and Linux keep the
/// plain path.
pub const OPENCODE_STUB_URL: &str = "file:///";

/// The absolute `<plugin-root>/dist/opencode.js` an installed stub re-exports: the first line that is
/// exactly `export { default } from "<target>";` (`/^export \{ default \} from "(.+)";$/m`). On Windows the
/// [`OPENCODE_STUB_URL`] in front is dropped and the URL's two escapes undone (`%25` and `%23`, the `%` and
/// `#` [`opencode_stub_url`] encodes), leaving the path the installer wrote (`C:/…`).
pub fn opencode_stub_target(text: &str) -> Option<std::borrow::Cow<'_, str>> {
    text.split(crate::base::jsstr::is_js_line_terminator)
        .find_map(|line| {
            let target = line
                .strip_prefix("export { default } from \"")?
                .strip_suffix("\";")?;
            // `.+` is greedy and `.` matches `"`, so the target is everything between the fixed ends.
            if target.is_empty() {
                return None;
            }
            if !cfg!(windows) {
                return Some(std::borrow::Cow::Borrowed(target));
            }
            match target.strip_prefix(OPENCODE_STUB_URL) {
                Some(path) if !path.is_empty() => Some(url_unescape(path)),
                Some(_) => None,
                None => Some(std::borrow::Cow::Borrowed(target)),
            }
        })
}

/// The Windows stub's target for `bundle` (`C:/…/dist/opencode.js`): [`OPENCODE_STUB_URL`], then the path
/// with `%` and `#` percent-encoded (a URL reads them as an escape and a fragment). Spaces and other letters
/// stay as they are: Node and Bun take them raw. `?` (a query) cannot be in a Windows path at all.
pub fn opencode_stub_url(bundle: &str) -> String {
    format!(
        "{OPENCODE_STUB_URL}{}",
        bundle.replace('%', "%25").replace('#', "%23")
    )
}

/// [`opencode_stub_url`]'s two escapes undone, left to right; any other `%` stays as written.
fn url_unescape(path: &str) -> std::borrow::Cow<'_, str> {
    if !path.contains('%') {
        return std::borrow::Cow::Borrowed(path);
    }
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(at) = rest.find('%') {
        out.push_str(rest.get(..at).unwrap_or_default());
        let after = rest.get(at + 1..).unwrap_or_default();
        let code = after.get(..2).unwrap_or_default();
        if code == "25" {
            out.push('%');
            rest = after.get(2..).unwrap_or_default();
        } else if code == "23" {
            out.push('#');
            rest = after.get(2..).unwrap_or_default();
        } else {
            out.push('%');
            rest = after;
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// Does a `git remote get-url origin` output name EXACTLY our repository? Anchored at both ends, the
/// host must be github.com, case-insensitive, optional `.git` and trailing `/` (`REMOTE_IS_OURS`). A
/// substring test would also accept `evil.example/KarrixLee/nomo` or `KarrixLee/nomo-evil`.
pub fn remote_is_ours(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let Some(rest) = [
        "https://github.com/",
        "ssh://git@github.com/",
        "git@github.com:",
    ]
    .iter()
    .find_map(|prefix| lower.strip_prefix(prefix)) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix("karrixlee/nomo") else {
        return false;
    };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    rest.is_empty() || rest == ".git"
}

/// Node's POSIX `path` functions, for path strings that are stored (a record's `gitDir`) and must be
/// byte-identical to what TypeScript stored. File access itself uses `std::path`.
///
/// WINDOWS (NOM-320): a hook's `cwd` there is `C:\Users\me\proj`, so `\` is a separator too and a drive
/// root (`C:\`, `C:/`) is a root like `/`; results are written with `/`, which Windows accepts, so a POSIX
/// path gives the same answer on both. Without this the label was the whole cwd and the git walk never
/// left it. A verbatim `\\?\` prefix is dropped; a UNC path (`\\server\share`) is not treated specially: its
/// leading `\\` collapses.
pub mod node {
    /// Which separators and roots a path string uses.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Style {
        /// `/` only (Node's `path.posix`), the stored TypeScript form.
        Posix,
        /// `/` and `\`, and a drive root.
        Windows,
    }

    const NATIVE: Style = if cfg!(windows) {
        Style::Windows
    } else {
        Style::Posix
    };

    fn is_sep(style: Style, c: char) -> bool {
        c == '/' || (style == Style::Windows && c == '\\')
    }

    /// The root `p` starts with and the rest: `("/", …)`, on Windows also `("C:\", …)` and `("\", …)`;
    /// `("", p)` for a relative path.
    fn split_root(style: Style, p: &str) -> (&str, &str) {
        // A verbatim path (`\\?\D:\x`, what `canonicalize` returns) is its plain form.
        let p = match style {
            Style::Windows => p.strip_prefix(r"\\?\").unwrap_or(p),
            Style::Posix => p,
        };
        let mut chars = p.chars();
        match (chars.next(), chars.next(), chars.next()) {
            (Some(c), ..) if is_sep(style, c) => p.split_at(1),
            (Some(d), Some(':'), Some(c))
                if style == Style::Windows && d.is_ascii_alphabetic() && is_sep(style, c) =>
            {
                p.split_at(3)
            }
            _ => ("", p),
        }
    }

    /// `root` written with `/`: `"/"`, or `"C:/"`.
    fn root_out(root: &str) -> String {
        match root.len() {
            0 => String::new(),
            1 => "/".to_owned(),
            _ => format!("{}/", root.get(..2).unwrap_or("")),
        }
    }

    /// `path.isAbsolute`.
    pub fn is_absolute(p: &str) -> bool {
        is_absolute_in(NATIVE, p)
    }

    pub(super) fn is_absolute_in(style: Style, p: &str) -> bool {
        !split_root(style, p).0.is_empty()
    }

    /// `path.normalize` (POSIX): resolves `.` and `..`, collapses repeated `/`, keeps one trailing `/`
    /// when the input had one, and `"."` for an empty relative result.
    pub fn normalize(p: &str) -> String {
        normalize_in(NATIVE, p)
    }

    pub(super) fn normalize_in(style: Style, p: &str) -> String {
        if p.is_empty() {
            return ".".to_owned();
        }
        let (root, rest) = split_root(style, p);
        let absolute = !root.is_empty();
        let trailing = p.ends_with(|c| is_sep(style, c));
        let mut parts: Vec<&str> = Vec::new();
        for segment in rest.split(|c| is_sep(style, c)) {
            match segment {
                "" | "." => {}
                ".." => {
                    if parts.last().is_some_and(|last| *last != "..") {
                        parts.pop();
                    } else if !absolute {
                        parts.push("..");
                    }
                }
                s => parts.push(s),
            }
        }
        let out = parts.join("/");
        if out.is_empty() {
            return if absolute {
                root_out(root)
            } else if trailing {
                "./".to_owned()
            } else {
                ".".to_owned()
            };
        }
        let out = if trailing { format!("{out}/") } else { out };
        format!("{}{out}", root_out(root))
    }

    /// `path.join(a, b)`: non-empty segments joined with `/`, then normalised.
    pub fn join(a: &str, b: &str) -> String {
        join_in(NATIVE, a, b)
    }

    pub(super) fn join_in(style: Style, a: &str, b: &str) -> String {
        let joined = match (a.is_empty(), b.is_empty()) {
            (true, true) => return ".".to_owned(),
            (true, false) => b.to_owned(),
            (false, true) => a.to_owned(),
            (false, false) => format!("{a}/{b}"),
        };
        normalize_in(style, &joined)
    }

    /// `path.dirname` (POSIX): trailing slashes ignored, `"/"` for the root, `"."` for a bare name.
    pub fn dirname(p: &str) -> String {
        dirname_in(NATIVE, p)
    }

    pub(super) fn dirname_in(style: Style, p: &str) -> String {
        if p.is_empty() {
            return ".".to_owned();
        }
        let (root, rest) = split_root(style, p);
        let or_root = || {
            if root.is_empty() {
                ".".to_owned()
            } else {
                root.to_owned()
            }
        };
        let trimmed = rest.trim_end_matches(|c| is_sep(style, c));
        if trimmed.is_empty() {
            return or_root();
        }
        match trimmed.rfind(|c| is_sep(style, c)) {
            None => or_root(),
            Some(index) => {
                let head = trimmed
                    .get(..index)
                    .unwrap_or("")
                    .trim_end_matches(|c| is_sep(style, c));
                if head.is_empty() {
                    or_root()
                } else {
                    format!("{root}{head}")
                }
            }
        }
    }

    /// `path.basename` (POSIX): the last segment, trailing slashes ignored, `""` for the root.
    pub fn basename(p: &str) -> &str {
        basename_in(NATIVE, p)
    }

    pub(super) fn basename_in(style: Style, p: &str) -> &str {
        let rest = split_root(style, p).1;
        let trimmed = rest.trim_end_matches(|c| is_sep(style, c));
        match trimmed.rfind(|c| is_sep(style, c)) {
            Some(index) => trimmed.get(index + 1..).unwrap_or(""),
            None => trimmed,
        }
    }

    /// Does `p` go through a folder called `name`: `<sep><name><sep>` inside it, where a separator is `/`
    /// and on Windows `\` too? TypeScript's `p.includes("/.codex/")`, which on Windows never saw a native
    /// `C:\Users\me\.codex\sessions\…` path (NOM-343).
    pub fn goes_through(p: &str, name: &str) -> bool {
        goes_through_in(NATIVE, p, name)
    }

    pub(super) fn goes_through_in(style: Style, p: &str, name: &str) -> bool {
        p.match_indices(name).any(|(at, _)| {
            let before = p.get(..at).and_then(|head| head.chars().next_back());
            let after = p
                .get(at + name.len()..)
                .and_then(|tail| tail.chars().next());
            before.is_some_and(|c| is_sep(style, c)) && after.is_some_and(|c| is_sep(style, c))
        })
    }

    /// `path.resolve(base, rel)` for a relative `rel`: joined onto `base` (itself made absolute against
    /// the process's working directory, as Node does), normalised, trailing slash dropped.
    pub fn resolve(base: &str, rel: &str) -> String {
        resolve_in(NATIVE, base, rel)
    }

    pub(super) fn resolve_in(style: Style, base: &str, rel: &str) -> String {
        let start = if is_absolute_in(style, rel) {
            rel.to_owned()
        } else if is_absolute_in(style, base) {
            format!("{base}/{rel}")
        } else {
            let cwd = std::env::current_dir()
                .map_or_else(|_| "/".to_owned(), |d| d.to_string_lossy().into_owned());
            format!("{cwd}/{base}/{rel}")
        };
        let normalized = normalize_in(style, &start);
        let root = split_root(style, &normalized).0.len();
        if normalized.len() > root.max(1) {
            normalized.trim_end_matches('/').to_owned()
        } else {
            normalized
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl EnvLookup + use<> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name: &str| map.get(name).cloned()
    }

    /// NOM-388: a release build reads every test seam as unset, the user's own settings as set; a developer's
    /// build reads both.
    #[test]
    fn a_release_build_reads_no_test_seam() {
        use crate::base::seams::Seams;
        let set = env_of(&[
            ("NOMO_TEST_NOW_MS", "1000"),
            ("NOMO_TEST_PLATFORM", "linux"),
            ("NOMO_TEST_UID", "4242"),
            ("NOMO_TEST_PROC_ROOT", "77"),
            ("NOMO_TEST_HOSTNAME", "stand-in"),
            ("NOMO_TEST_WRITE_GATE", "/x/gate"),
            ("NOMO_TEST_LAN_ANY_EXE", "1"),
            ("NOMO_TEST_PANIC", "cc-status"),
            ("NOMO_CURSOR_INSTALL_TEST_GATE", "/x/dir"),
            ("NOMO_CC_DIR", "/x/cc"),
            ("NOMO_POLL_MS", "100"),
        ]);
        let release = |name: &str| seam_gated(&set, name, false);
        let dev = |name: &str| seam_gated(&set, name, true);

        for name in [
            "NOMO_TEST_PANIC",
            "NOMO_CURSOR_INSTALL_TEST_GATE",
            "NOMO_POLL_MS",
        ] {
            assert_eq!(release(name), None, "{name}");
            assert!(dev(name).is_some(), "{name}");
        }
        assert_eq!(release("NOMO_CC_DIR").as_deref(), Some("/x/cc"));

        let seams = Seams::from_env(&release);
        assert!(seams.clock.now().0 > 1_700_000_000_000, "the real clock");
        assert_eq!(seams.test_platform, None);
        assert_eq!(seams.test_uid, None);
        assert_eq!(seams.proc_scope_root, None);
        assert_eq!(seams.hostname, None);
        assert_eq!(seams.write_gate, None);
        assert!(
            !seams.lan_any_exe,
            "a release binds LAN only as the installed engine"
        );
        assert!(
            (seams.poll_ms - Seams::DEFAULT_POLL_MS).abs() < f64::EPSILON,
            "an unnamed seam (NOM-389)"
        );

        let seams = Seams::from_env(&dev);
        assert_eq!(seams.clock.now().0 / 100_000, 0, "the seam's clock");
        assert_eq!(seams.test_platform.as_deref(), Some("linux"));
        assert_eq!(seams.test_uid, Some(4242));
        assert!(seams.lan_any_exe);
    }

    #[test]
    fn test_seams_are_named_nomo_test_or_nomo_something_test_or_listed() {
        for seam in [
            "NOMO_TEST_NOW_MS",
            "nomo_test_uid",
            "NOMO_DEVIN_INSTALL_TEST_GATE",
            "NOMO_TEST_",
            "NOMO_WORKER_URL",
            "nomo_skip_watchdog",
        ] {
            assert!(is_test_seam(seam), "{seam}");
        }
        for not in [
            "NOMO_CC_DIR",
            "NOMO_HOOK_PPID",
            "NOMO_DISABLE_AUTOUPDATE",
            "NOMO_WORKER_URL_X",
            "NOMO_TESTS",
            "MY_TEST_VAR",
            "NOMOX_TEST_Y",
            "NOMO",
            "",
            "TEST_",
        ] {
            assert!(!is_test_seam(not), "{not}");
        }
    }

    /// NOM-389: every `"NOMO_…"` literal in the engine's source is a test seam ([`is_test_seam`]) or on this
    /// keep-list, so a new variable cannot be read in a release build until someone decides it should be.
    #[test]
    fn every_nomo_variable_in_the_engine_is_a_seam_or_kept() {
        const KEPT: [&str; 18] = [
            // Read in a release build on purpose: the state folder (the shell launchers read it too), the
            // markers our own launchers set for their children, the user's settings.
            "NOMO_CC_DIR",
            "NOMO_HOOK_PPID",
            "NOMO_AGY_SYNC",
            "NOMO_AI_*",
            "NOMO_DISABLE_AUTOUPDATE",
            "NOMO_ALLOW_ELEVATED",
            // Gated on their own (`SEAMS_HONOURED`, `DEV_BUILD`), or test code only.
            "NOMO_AGY_BIN",
            "NOMO_MUSE_BIN",
            "NOMO_UPDATE_MANIFEST_URL",
            "NOMO_CQ_*",
            // Compile time (`env!`), never read from a running process.
            "NOMO_DEV_BUILD",
            "NOMO_PLUGIN_VERSION",
            "NOMO_OS_ARCH",
            "NOMO_BUILD_STAMP",
            "NOMO_VERSION",
            // The tests' own examples of names that are not seams.
            "NOMO_TESTS",
            "NOMO_WORKER_URL_X",
            "NOMO_SOME_FUTURE_SETTING",
        ];
        let kept = |name: &str| {
            KEPT.iter().any(|k| {
                k.strip_suffix('*')
                    .map_or(*k == name, |prefix| name.starts_with(prefix))
            })
        };
        let mut dirs = vec![PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
        let (mut seen, mut ungated) = (0, Vec::new());
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    // A piece between two quotes that is wholly a variable name is that literal.
                    for name in text.split('"').filter(|p| {
                        p.len() > 5
                            && p.starts_with("NOMO_")
                            && p.bytes()
                                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                    }) {
                        seen += 1;
                        if !is_test_seam(name) && !kept(name) {
                            ungated.push(format!("{name} ({})", path.display()));
                        }
                    }
                }
            }
        }
        assert!(seen > 100, "found only {seen} names");
        assert!(ungated.is_empty(), "neither a seam nor kept: {ungated:?}");
    }

    #[cfg(unix)] // HOME, `/` roots, modes and links: Unix paths
    #[test]
    fn the_guard_checks_the_root_then_its_folders_and_tightens_them() -> std::io::Result<()> {
        use crate::base::fsx::{DirProblem, testdir::TestDir};
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let dir = TestDir::new("guard");
        let me = std::fs::metadata(dir.path())?.uid();
        let paths = StatePaths::at(dir.path().join("cc"));
        assert_eq!(paths.guard(me), Ok(vec![]), "a state folder not made yet");
        assert_eq!(
            StatePaths::at("rel/cc").guard(me),
            Err(StateProblem {
                folder: "state",
                problem: DirProblem::Relative
            })
        );
        let open = || std::fs::Permissions::from_mode(0o777);
        std::fs::create_dir_all(paths.sessions_dir())?;
        std::fs::set_permissions(paths.root(), open())?;
        std::fs::set_permissions(paths.sessions_dir(), open())?;
        assert_eq!(
            paths.guard(me),
            Ok(vec![
                OpenedFolder {
                    folder: "state",
                    from: 0o777
                },
                OpenedFolder {
                    folder: "sessions",
                    from: 0o777
                },
            ])
        );
        // Only group- or world-READABLE (no write bit): tightened silently, nothing to distrust.
        std::fs::set_permissions(paths.root(), std::fs::Permissions::from_mode(0o755))?;
        assert_eq!(paths.guard(me), Ok(vec![]));
        assert_eq!(std::fs::metadata(paths.root())?.mode() & 0o777, 0o700);
        for folder in [paths.root().to_owned(), paths.sessions_dir()] {
            assert_eq!(
                std::fs::metadata(&folder)?.mode() & 0o777,
                0o700,
                "{folder:?}"
            );
        }
        let problem = |folder, problem| Err(StateProblem { folder, problem });
        assert_eq!(paths.guard(me + 1), problem("state", DirProblem::Owner));
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere)?;
        std::os::unix::fs::symlink(&elsewhere, paths.cursor_ignored_dir())?;
        assert_eq!(paths.guard(me), problem("cursor-ignored", DirProblem::Link));
        std::fs::remove_file(paths.cursor_ignored_dir())?;
        std::fs::remove_dir(paths.sessions_dir())?;
        std::os::unix::fs::symlink(&elsewhere, paths.sessions_dir())?;
        assert_eq!(paths.guard(me), problem("sessions", DirProblem::Link));
        let linked_root = StatePaths::at(dir.path().join("linked"));
        std::os::unix::fs::symlink(paths.root(), linked_root.root())?;
        assert_eq!(linked_root.guard(me), problem("state", DirProblem::Link));
        assert_eq!(
            problem("sessions", DirProblem::NotDir).map_err(|e: StateProblem| e.to_string()),
            Err::<Vec<OpenedFolder>, _>("sessions:not-dir".to_owned())
        );
        Ok(())
    }

    /// NOM-266: `lstat("/x/cc/")` resolves a link at `/x/cc`, so a trailing slash on `NOMO_CC_DIR` would hide
    /// a linked state folder from the guard. The root is stripped of trailing slashes once, at the source.
    #[cfg(unix)] // HOME, `/` roots, modes and links: Unix paths
    #[test]
    fn a_trailing_slash_never_hides_a_linked_state_folder() -> std::io::Result<()> {
        use crate::base::fsx::{DirProblem, testdir::TestDir};
        use std::os::unix::fs::MetadataExt as _;
        let dir = TestDir::new("guard-slash");
        let me = std::fs::metadata(dir.path())?.uid();
        let real = dir.path().join("real");
        std::fs::create_dir(&real)?;
        let link = dir.path().join("cc");
        std::os::unix::fs::symlink(&real, &link)?;
        for spelled in ["", "/", "//"] {
            let value = format!("{}{spelled}", link.display());
            let paths = StatePaths::from_env(&env_of(&[("NOMO_CC_DIR", &value)]));
            assert_eq!(
                paths.guard(me),
                Err(StateProblem {
                    folder: "state",
                    problem: DirProblem::Link
                }),
                "{value:?}"
            );
            assert_eq!(paths.root().as_os_str(), link.as_os_str(), "{value:?}");
        }
        assert_eq!(
            StatePaths::from_env(&env_of(&[("NOMO_CC_DIR", "/")])).root(),
            Path::new("/")
        );
        Ok(())
    }

    #[cfg(unix)] // HOME, `/` roots, modes and links: Unix paths
    #[test]
    fn anchored_makes_only_a_relative_root_absolute() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            StatePaths::at("rel/cc").anchored().root(),
            cwd.join("rel/cc")
        );
        assert_eq!(
            StatePaths::at("/abs/cc").anchored().root(),
            Path::new("/abs/cc")
        );
    }

    /// NOM-319: on Windows the state folder is under the profile folder whatever shell started the hook: Git
    /// Bash sets HOME (its own spelling, or anything a profile script put there), cmd and PowerShell do not.
    #[cfg(windows)]
    #[test]
    fn the_windows_state_folder_ignores_home() {
        let profile = r"C:\Users\me";
        let cmd = StatePaths::from_env(&env_of(&[("USERPROFILE", profile)]));
        assert_eq!(cmd.root(), Path::new(r"C:\Users\me\.config\cc-status"));
        for home in ["/c/Users/me", r"C:\Users\me", r"D:\elsewhere", ""] {
            let git_bash =
                StatePaths::from_env(&env_of(&[("USERPROFILE", profile), ("HOME", home)]));
            assert_eq!(git_bash.root(), cmd.root(), "HOME={home}");
        }
        assert_eq!(
            StatePaths::from_env(&env_of(&[("HOME", "/c/Users/me")])).root(),
            Path::new(r"undefined\.config\cc-status")
        );
        // NOMO_CC_DIR still wins, and a trailing separator of either kind is dropped.
        for (set, want) in [
            (r"D:\cc\", r"D:\cc"),
            ("D:/cc/", "D:/cc"),
            (r"D:\cc", r"D:\cc"),
        ] {
            let paths =
                StatePaths::from_env(&env_of(&[("USERPROFILE", profile), ("NOMO_CC_DIR", set)]));
            assert_eq!(paths.root(), Path::new(want), "{set}");
        }
    }

    #[cfg(unix)] // HOME, `/` roots, modes and links: Unix paths
    #[test]
    fn cc_dir_resolution_matches_the_typescript_or_chain() {
        assert_eq!(
            StatePaths::from_env(&env_of(&[("NOMO_CC_DIR", "/x"), ("HOME", "/h")])).root(),
            Path::new("/x")
        );
        assert_eq!(
            StatePaths::from_env(&env_of(&[("NOMO_CC_DIR", ""), ("HOME", "/h")])).root(),
            Path::new("/h/.config/cc-status")
        );
        assert_eq!(
            StatePaths::from_env(&env_of(&[])).root(),
            Path::new("undefined/.config/cc-status")
        );
        let p = StatePaths::at("/s");
        assert_eq!(p.last_hook(Agent::Codex), Path::new("/s/last-hook-codex"));
        assert_eq!(p.config(), Path::new("/s/config.json"));
    }

    #[cfg(unix)] // HOME, `/` roots, modes and links: Unix paths
    #[test]
    fn homes() {
        let env = env_of(&[
            ("HOME", "/h"),
            ("CODEX_HOME", ""),
            ("CURSOR_CONFIG_DIR", "/c"),
        ]);
        assert_eq!(codex_home(&env), "/h/.codex");
        assert_eq!(cursor_home(&env), "/c");
        assert_eq!(
            codex_app_server_socket(&env),
            "/h/.codex/app-server-control/app-server-control.sock"
        );
        assert_eq!(
            opencode_stub_paths(&env)[1],
            "/h/.config/opencode/plugin/nomo.js"
        );
    }

    #[test]
    fn stub_target_and_remote() {
        assert_eq!(
            opencode_stub_target("// x\nexport { default } from \"/p/dist/opencode.js\";\n")
                .as_deref(),
            Some("/p/dist/opencode.js")
        );
        assert_eq!(opencode_stub_target("export { default } from \"\";"), None);
        for ok in [
            "https://github.com/KarrixLee/nomo",
            "git@github.com:karrixlee/NOMO.git",
            "ssh://git@github.com/KarrixLee/nomo.git/",
        ] {
            assert!(remote_is_ours(ok), "{ok}");
        }
        for bad in [
            "https://evil.example/KarrixLee/nomo",
            "https://github.com/KarrixLee/nomo-evil",
            "https://github.com/x/KarrixLee/nomo",
        ] {
            assert!(!remote_is_ours(bad), "{bad}");
        }
    }

    #[test]
    fn node_path_rules() {
        assert_eq!(node::join("/a/b/", ".git"), "/a/b/.git");
        assert_eq!(node::join("a//b", ".git"), "a/b/.git");
        assert_eq!(node::join("/a/./c/..", ".git"), "/a/.git");
        assert_eq!(node::dirname("/a/b"), "/a");
        assert_eq!(node::dirname("/a/b/"), "/a");
        assert_eq!(node::dirname("/a"), "/");
        assert_eq!(node::dirname("/"), "/");
        assert_eq!(node::dirname("a"), ".");
        assert_eq!(node::dirname("."), ".");
        assert_eq!(node::basename("/a/b/"), "b");
        assert_eq!(node::basename("/"), "");
        assert_eq!(
            node::resolve("/r/sub", "../.git/modules/x"),
            "/r/.git/modules/x"
        );
        assert_eq!(node::resolve("/r", "x/"), "/r/x");
        assert_eq!(node::normalize("/../x"), "/x");
        assert_eq!(node::normalize("a/../../b"), "../b");
        assert_eq!(node::normalize("./"), "./");
        assert_eq!(node::normalize("a/"), "a/");
    }

    /// The Windows rules (NOM-320), checked on every platform; POSIX paths give the POSIX answers there.
    #[test]
    fn node_path_rules_on_windows() {
        use node::Style::{Posix, Windows};
        let cwd = r"C:\Users\me\wt";
        assert_eq!(node::basename_in(Windows, cwd), "wt");
        assert_eq!(node::basename_in(Windows, r"C:\Users\me\wt\"), "wt");
        assert_eq!(node::basename_in(Posix, cwd), cwd, "one segment on POSIX");
        assert_eq!(node::dirname_in(Windows, cwd), r"C:\Users\me");
        assert_eq!(node::dirname_in(Windows, r"C:\Users"), r"C:\");
        assert_eq!(
            node::dirname_in(Windows, r"C:\"),
            r"C:\",
            "the walk stops at the drive root"
        );
        assert!(node::is_absolute_in(Windows, cwd));
        assert!(node::is_absolute_in(Windows, "C:/x"));
        assert!(!node::is_absolute_in(Windows, "C:x"));
        assert!(!node::is_absolute_in(Posix, cwd));
        assert_eq!(node::join_in(Windows, cwd, ".git"), "C:/Users/me/wt/.git");
        assert_eq!(
            node::resolve_in(Windows, r"C:\r\sub", "../.git/modules/x"),
            "C:/r/.git/modules/x"
        );
        assert_eq!(node::resolve_in(Windows, r"C:\r", r"C:\other\"), "C:/other");
        assert_eq!(node::normalize_in(Windows, r"C:\..\x"), "C:/x");
        assert_eq!(node::normalize_in(Windows, r"C:\"), "C:/");
        assert_eq!(
            node::join_in(Windows, r"\\?\D:\a\plugin", "scripts/x.sh"),
            "D:/a/plugin/scripts/x.sh"
        );
        assert_eq!(node::basename_in(Windows, r"\\?\D:\a\plugin"), "plugin");
        // A transcript under the Codex folder, either way it is spelled (NOM-343).
        let rollout = r"C:\Users\me\.codex\sessions\2026\12\07\rollout-s1.jsonl";
        assert!(node::goes_through_in(Windows, rollout, ".codex"));
        assert!(node::goes_through_in(
            Windows,
            "C:/Users/me/.codex/sessions/r.jsonl",
            ".codex"
        ));
        assert!(node::goes_through_in(
            Windows,
            r"\\?\C:\Users\me\.codex/sessions\r",
            ".codex"
        ));
        assert!(
            !node::goes_through_in(Posix, rollout, ".codex"),
            "one segment on POSIX"
        );
        for (p, through) in [
            ("/h/.codex/sessions/r.jsonl", true),
            ("/h/x.codex/sessions/r.jsonl", false),
            ("/h/.codexes/r.jsonl", false),
            ("/h/.codex", false),
            (".codex/sessions/r.jsonl", false),
            ("/h/.claude/projects/.codex.jsonl", false),
            ("/a/.codex.codex/.codex/r", true),
        ] {
            assert_eq!(node::goes_through_in(Windows, p, ".codex"), through, "{p}");
            assert_eq!(node::goes_through_in(Posix, p, ".codex"), through, "{p}");
            assert_eq!(p.contains("/.codex/"), through, "the TypeScript rule: {p}");
        }
        for p in ["/a/b/", "a//b", "/a/./c/..", "/", ".", "a/../../b", "./"] {
            assert_eq!(
                node::normalize_in(Windows, p),
                node::normalize_in(Posix, p),
                "{p}"
            );
            assert_eq!(
                node::dirname_in(Windows, p),
                node::dirname_in(Posix, p),
                "{p}"
            );
            assert_eq!(
                node::basename_in(Windows, p),
                node::basename_in(Posix, p),
                "{p}"
            );
        }
    }

    /// `spec/vectors/ledger-misc-opencode-update.json`: `REMOTE_IS_OURS.test(url)` per origin URL.
    #[test]
    fn ledger_misc_opencode_update_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-misc-opencode-update.json") {
            assert_eq!(
                Some(remote_is_ours(str_at(&r, "/input"))),
                r["expected"].as_bool(),
                "{}",
                str_at(&r, "/name")
            );
        }
    }

    /// HK-130: `opencodeStubPaths` — `${XDG_CONFIG_HOME:-~/.config}/opencode/plugins/nomo.js` FIRST,
    /// then the legacy `plugin/nomo.js`; `opencodeStubTarget` is `/^export \{ default \} from "(.+)";$/m`.
    #[cfg(unix)] // HOME, `/` roots, modes and links: Unix paths
    #[test]
    fn opencode_stub_paths_and_target() {
        assert_eq!(
            opencode_stub_paths(&env_of(&[("HOME", "/h")])),
            [
                "/h/.config/opencode/plugins/nomo.js",
                "/h/.config/opencode/plugin/nomo.js"
            ]
        );
        assert_eq!(
            opencode_stub_paths(&env_of(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "/x")])),
            ["/x/opencode/plugins/nomo.js", "/x/opencode/plugin/nomo.js"]
        );
        // `${XDG_CONFIG_HOME:-…}`: empty counts as unset.
        assert_eq!(
            opencode_stub_paths(&env_of(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "")]))[0],
            "/h/.config/opencode/plugins/nomo.js"
        );

        let line = "export { default } from \"/p/dist/opencode.js\";";
        assert_eq!(
            opencode_stub_target(line).as_deref(),
            Some("/p/dist/opencode.js")
        );
        // Multiline: the matching line may sit anywhere; the first match wins.
        assert_eq!(
            opencode_stub_target(&format!(
                "// a\n{line}\nexport {{ default }} from \"/q.js\";\n"
            ))
            .as_deref(),
            Some("/p/dist/opencode.js")
        );
        // `.+` is greedy over `"`.
        assert_eq!(
            opencode_stub_target("export { default } from \"a\"b\";").as_deref(),
            Some("a\"b")
        );
        // Anchored at both ends of the line.
        for miss in [
            " export { default } from \"/p.js\";",
            "export { default } from \"/p.js\"; ",
            "export { default } from \"/p.js\"",
            "export {default} from \"/p.js\";",
            "export { default } from \"\";",
            "",
        ] {
            assert_eq!(opencode_stub_target(miss), None, "{miss:?}");
        }
    }

    /// Windows: the stub's file URL reads back as the path the installer wrote, which `opencode-update`
    /// accepts as an absolute checkout bundle; a plain path (a hand-written stub) still reads as itself.
    #[cfg(windows)]
    #[test]
    fn a_windows_stub_reads_back_as_its_path() {
        let path = "C:/Users/김 철수/.nomo/plugin/dist/opencode.js";
        let stub =
            format!("// nomo-opencode-install\nexport {{ default }} from \"file:///{path}\";\n");
        assert_eq!(opencode_stub_target(&stub).as_deref(), Some(path));
        assert_eq!(
            crate::commands::opencode_update::accepted_target(&stub).as_deref(),
            Some(path)
        );
        assert_eq!(
            opencode_stub_target(&format!("export {{ default }} from \"{path}\";")).as_deref(),
            Some(path)
        );
        assert_eq!(
            opencode_stub_target("export { default } from \"file:///\";"),
            None
        );
        // `%` and `#` go through the URL encoded and come back as written (`%2523` is a literal `%23`).
        let odd = "C:/Users/a%23b #1 50%/.nomo/plugin/dist/opencode.js";
        let url = opencode_stub_url(odd);
        assert_eq!(
            url,
            "file:///C:/Users/a%2523b %231 50%25/.nomo/plugin/dist/opencode.js"
        );
        let stub = format!("export {{ default }} from \"{url}\";");
        assert_eq!(opencode_stub_target(&stub).as_deref(), Some(odd));
    }
}
