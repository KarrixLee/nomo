//! The seven agents `nomo setup` knows, and what each one's row says and does.
//!
//! A BOOTSTRAPPER, NOT A PACKAGE MANAGER. Claude Code and Codex own install AND update through their own
//! marketplaces, in version-pinned caches they evict on upgrade, so their legs drive the host's own command and
//! nothing here writes into ~/.claude or ~/.codex. OpenCode, Cursor, Antigravity, Devin and Muse Code
//! install from `~/.nomo` (a git checkout, or the Nomo app's copy): the checkout's own engine runs its own
//! `nomo setup <agent>-install` leg, so the code that writes the hook lines is always the code those lines run.
//!
//! IT UPDATES TOO, BUT ONLY ONE LEG DOES IT FOR YOU. For an agent that already has Nomo the row is an update:
//! OpenCode's runs the checkout's own `opencode-update` (the SAME code `/nomo-update` runs); Claude Code and
//! Codex print their own update command and run nothing (re-adding a marketplace someone repointed at a local
//! checkout would silently send their next update somewhere else).
//!
//! `detect` is "is this agent on this machine at all" (binary or config folder); `install` checks its own
//! prerequisite loudly rather than assuming detect implied it.

use std::path::Path;

use super::ctx::{CLONE_URL, Checkout, Ctx, OnOff, REPO, RunOpts};
use crate::base::paths::{MUSE_HOOK_MARKER, cursor_home, muse_config_dir, process_env};
use crate::base::program::find_muse;

/// `claude plugin <verb> nomo-cc@<marketplace>`, under the key Claude Code lists Nomo by (`installed`, from
/// `agents::claude::nomo_plugin`: the user may have added the marketplace under another name), else `nomo`.
pub fn claude_plugin_command(verb: &str, installed: &Installed) -> String {
    let marketplace = match installed {
        Installed::Marketplace(name) => name.as_str(),
        _ => "nomo",
    };
    format!("claude plugin {verb} nomo-cc@{marketplace}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentId {
    Claude,
    Codex,
    OpenCode,
    Cursor,
    Antigravity,
    Devin,
    Muse,
}

/// Every agent, in the order the picker and the run show them.
pub const ALL: [AgentId; 7] = [
    AgentId::Claude,
    AgentId::Codex,
    AgentId::OpenCode,
    AgentId::Cursor,
    AgentId::Antigravity,
    AgentId::Devin,
    AgentId::Muse,
];

/// Is Nomo already installed for an agent?
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Installed {
    #[default]
    No,
    Yes,
    /// Claude Code / Codex: found in the host's plugin cache, under this marketplace NAME (user-chosen; Codex's
    /// update command names it).
    Marketplace(String),
    /// Devin: the native Devin plugin owns it (its own skills, /nomo:*).
    DevinPlugin,
}

impl Installed {
    pub fn yes(&self) -> bool {
        *self != Installed::No
    }
}

/// What preflight learned about one agent. Read by the plan on EVERY picker keypress, so nothing here may fork
/// or touch the network (that is why it is a cache and not a function).
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub installed: Installed,
    pub lines: Option<Vec<String>>,
}

pub static NO_STATUS: Status = Status {
    installed: Installed::No,
    lines: None,
};

/// A failed leg: what went wrong, and what to run by hand.
#[derive(Debug)]
pub struct Failure {
    pub error: String,
    pub hint: String,
    /// It failed because this computer has no Git ([`Ctx::git_folder`], NOM-400): `--json` says `"needs":"git"`,
    /// and Nomo Desktop's menu offers to get it.
    pub needs_git: bool,
}

/// What to do when Git is missing, in plain words: where to get it on this OS.
const GET_GIT: &str = if cfg!(windows) {
    "Install Git for Windows from https://git-scm.com/download/win (the standard options are fine),\nthen run this again."
} else if cfg!(target_os = "macos") {
    "Install Apple's free command line tools, which include Git: run `xcode-select --install`\nand click Install, then run this again."
} else {
    "Install Git (for example `sudo apt install git`), then run this again."
};

impl Failure {
    pub fn new(error: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            hint: hint.into(),
            needs_git: false,
        }
    }

    /// Setting up `who` needs Git, and this computer has none (NOM-400).
    pub fn needs_git(who: &str) -> Self {
        Self {
            error: format!("Git isn't installed on this computer, and setting up {who} needs it"),
            hint: GET_GIT.to_owned(),
            needs_git: true,
        }
    }
}

/// What a leg that worked did (the `--json` result).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    Installed,
    Updated,
    /// Nothing run: the host owns its updates (`update`: the command it prints, if any).
    AlreadyInstalled {
        update: Option<String>,
    },
}

impl AgentId {
    pub const fn index(self) -> usize {
        self as usize
    }
    pub const fn id(self) -> &'static str {
        match self {
            AgentId::Claude => "claude",
            AgentId::Codex => "codex",
            AgentId::OpenCode => "opencode",
            AgentId::Cursor => "cursor",
            AgentId::Antigravity => "antigravity",
            AgentId::Devin => "devin",
            AgentId::Muse => "muse",
        }
    }
    pub const fn label(self) -> &'static str {
        match self {
            AgentId::Claude => "Claude Code",
            AgentId::Codex => "OpenAI Codex",
            AgentId::OpenCode => "OpenCode",
            AgentId::Cursor => "Cursor",
            AgentId::Antigravity => "Antigravity",
            AgentId::Devin => "Devin",
            AgentId::Muse => "Muse Code",
        }
    }
    pub fn from_id(id: &str) -> Option<Self> {
        ALL.into_iter().find(|a| a.id() == id)
    }
    /// The agents whose installer NEEDS the host's own folder (it merges into a file there): under `--all` on a
    /// machine without them they are skipped rather than failed. Naming one still tries, and fails clearly.
    pub const fn skip_undetected_under_all(self) -> bool {
        matches!(
            self,
            AgentId::Cursor | AgentId::Antigravity | AgentId::Devin | AgentId::Muse
        )
    }
    /// Installs from `~/.nomo` (what `--ref` pins).
    pub const fn from_checkout(self) -> bool {
        !matches!(self, AgentId::Claude | AgentId::Codex)
    }
    /// The checkout leg (`nomo setup <this>`).
    pub const fn leg(self) -> Option<&'static str> {
        match self {
            AgentId::OpenCode => Some("opencode-install"),
            AgentId::Cursor => Some("cursor-install"),
            AgentId::Antigravity => Some("antigravity-install"),
            AgentId::Devin => Some("devin-install"),
            AgentId::Muse => Some("muse-install"),
            AgentId::Claude | AgentId::Codex => None,
        }
    }
    /// Set up by `nomo setup` on Windows too (NOM-333, NOM-334): Claude Code's hooks are exec form, so no
    /// shell runs them, OpenCode's plugin starts the engine itself, and Muse Code's line is one quoted program
    /// (`installer_lines::muse_windows_command`). The others get one line
    /// (`windows::agent_line`).
    pub const fn on_windows(self) -> bool {
        matches!(self, AgentId::Claude | AgentId::OpenCode | AgentId::Muse)
    }
    /// The host's own uninstall, for the agents whose install belongs to their host (Claude Code's under the
    /// key it lists Nomo by: [`claude_plugin_command`]).
    pub const fn manual_uninstall(self) -> Option<&'static str> {
        match self {
            AgentId::Claude => Some("claude plugin uninstall nomo-cc@nomo"),
            AgentId::Codex => Some("codex plugin remove nomo@nomo"),
            _ => None,
        }
    }
}

/// Is Nomo in this host's plugin cache (`<cache>/<marketplace>/<plugin>/`)? The marketplace folder name is
/// the user's, so it is scanned; the plugin folder name is ours. DELIBERATELY BIASED TOWARDS "yes": a cache
/// folder can outlive an uninstall, and the cost of that mistake is a printed update command the user can
/// ignore, while the opposite runs `marketplace add` over a source they repointed. No version is reported:
/// the cache keeps every version a host ever fetched.
fn host_has_nomo(cache: &str, plugin: &str) -> Option<String> {
    super::dir_names(cache)
        .into_iter()
        .find(|mp| Path::new(&format!("{cache}/{mp}/{plugin}")).exists())
}

/// `source_type` of one Codex marketplace in ~/.codex/config.toml: "git" (Codex holds a snapshot that
/// `codex plugin marketplace upgrade` refreshes) or "local" (read live; nothing to run). A five-line scan, not
/// a TOML parser; both spellings Codex writes are accepted (`[marketplaces.nomo]`, `[marketplaces."my nomo"]`).
fn codex_marketplace_source_type(home: &str, name: &str) -> Option<String> {
    let text = super::read_text(&format!("{home}/.codex/config.toml"))?;
    let bare = format!("[marketplaces.{name}]");
    let quoted = format!("[marketplaces.\"{name}\"]");
    let mut in_section = false;
    for raw in text.split('\n') {
        let line = raw.trim();
        if line.starts_with('[') {
            in_section = line == bare || line == quoted;
            continue;
        }
        if !in_section {
            continue;
        }
        // `/^source_type\s*=\s*"([^"]*)"/`
        let Some(rest) = line.strip_prefix("source_type") else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('"') else {
            continue;
        };
        if let Some(end) = value.find('"') {
            return value.get(..end).map(str::to_owned);
        }
    }
    None
}

/// The program setup runs as Claude Code: `claude` when [`find_program`](crate::base::program::find_program)
/// finds one it can start (on Windows a `.exe`, never npm's `claude.cmd`, which needs cmd.exe), else, on
/// Windows, the native exe npm installed behind that `claude.cmd` ([`npm_native_claude`]), by its absolute
/// path. `Err(true)`: there is a `claude.cmd` but no native exe behind it.
fn claude_program(env: &impl crate::base::paths::EnvLookup) -> Result<String, bool> {
    if crate::base::program::find_program("claude", env).is_ok() {
        return Ok("claude".to_owned());
    }
    if !cfg!(windows) {
        return Err(false);
    }
    npm_native_claude(crate::base::program::search_dirs(env))
}

/// npm's global layout on Windows: `<prefix>\claude.cmd` beside
/// `<prefix>\node_modules\@anthropic-ai\claude-code\bin\claude.exe`, the package's `bin` since 2.1.113
/// (before, `cli.js`, which needs node). Only a file that starts as a Windows program does (`MZ`): until the
/// package's postinstall copies the native build over it, that path holds a 500-byte shell-text
/// placeholder. In `dirs` ([`search_dirs`](crate::base::program::search_dirs): `PATH`, then `%APPDATA%\npm`
/// among the install folders).
fn npm_native_claude(dirs: Vec<std::path::PathBuf>) -> Result<String, bool> {
    let mut shim = false;
    for dir in dirs {
        if !dir.join("claude.cmd").is_file() {
            continue;
        }
        shim = true;
        let exe = [
            "node_modules",
            "@anthropic-ai",
            "claude-code",
            "bin",
            "claude.exe",
        ]
        .iter()
        .fold(dir, |p, part| p.join(part));
        let native = std::fs::File::open(&exe).and_then(|mut f| {
            let mut head = [0_u8; 2];
            std::io::Read::read_exact(&mut f, &mut head).map(|()| head)
        });
        if exe.is_file()
            && native.is_ok_and(|head| &head == b"MZ")
            && let Some(text) = exe.to_str()
        {
            return Ok(text.to_owned());
        }
    }
    Err(shim)
}

fn file_contains(path: &str, needle: &str) -> bool {
    super::read_text(path).is_some_and(|t| t.contains(needle))
}

impl Ctx {
    pub fn detect(&self, agent: AgentId) -> bool {
        let home = &self.home;
        match agent {
            // An npm `claude.cmd` with no native exe behind it counts: its leg then says what to do.
            AgentId::Claude => {
                claude_program(&process_env) != Err(false)
                    || Self::exists(&format!("{home}/.claude"))
            }
            AgentId::Codex => Self::has_program("codex") || Self::exists(&format!("{home}/.codex")),
            AgentId::OpenCode => {
                Self::has_program("opencode") || self.config_home().join("opencode").exists()
            }
            AgentId::Cursor => {
                Self::has_program("cursor-agent")
                    || Self::has_program("cursor")
                    || Self::exists(&cursor_home(&process_env))
            }
            AgentId::Antigravity => {
                Self::has_program("agy") || Self::exists(&format!("{home}/.gemini/config"))
            }
            AgentId::Devin => {
                Self::has_program("devin") || Self::exists(&format!("{home}/.config/devin"))
            }
            AgentId::Muse => {
                find_muse(&process_env).is_ok() || Self::exists(&muse_config_dir(&process_env))
            }
        }
    }

    pub fn installed(&self, agent: AgentId) -> Installed {
        let home = &self.home;
        let yes = |b: bool| if b { Installed::Yes } else { Installed::No };
        match agent {
            // Claude Code's own registry, not its cache (a cache folder outlives `claude plugin uninstall`).
            AgentId::Claude => crate::agents::claude::nomo_plugin(home, &process_env)
                .and_then(|p| p.key.split_once('@').map(|(_, mp)| mp.to_owned()))
                .map_or(Installed::No, Installed::Marketplace),
            AgentId::Codex => host_has_nomo(&format!("{home}/.codex/plugins/cache"), "nomo")
                .map_or(Installed::No, Installed::Marketplace),
            // Updatable: the checkout has its engine, whose `opencode-update` knows how, AND OpenCode loads it
            // through Nomo's global stub, which is what that updater follows (no stub: it refuses, so
            // `uninstall --opencode`, which keeps the checkout, then setup again would fail). Otherwise the
            // install path: it pulls an older ~/.nomo (bringing an engine) and writes the stub.
            AgentId::OpenCode => yes(Self::exists(&self.engine())
                && super::installed::opencode_stub(&process_env).is_some()),
            // Our own bundle name in the agent's own file: one only Nomo ships.
            AgentId::Cursor => yes(file_contains(
                &format!("{}/hooks.json", cursor_home(&process_env)),
                "cursor-status.mjs",
            )),
            AgentId::Antigravity => yes(file_contains(
                &format!("{home}/.gemini/config/hooks.json"),
                "antigravity-hook.sh",
            )),
            AgentId::Devin => {
                let lock =
                    super::read_text(&format!("{home}/.local/share/devin/cli/plugins/lock.json"))
                        .unwrap_or_default();
                if crate::agents::devin::hook::plugin_installed(&lock) {
                    Installed::DevinPlugin
                } else {
                    yes(file_contains(
                        &format!("{home}/.config/devin/config.json"),
                        "devin-status.mjs",
                    ))
                }
            }
            // The entry's own name: the Windows line names no `.mjs`.
            AgentId::Muse => yes(file_contains(
                &format!("{}/settings.json", muse_config_dir(&process_env)),
                MUSE_HOOK_MARKER,
            )),
        }
    }

    /// The first plan line of a checkout leg that is not installed yet: where `~/.nomo` comes from.
    fn checkout_step(&self) -> Option<String> {
        if let Some(from) = &self.from {
            return Some(format!("copy {from} to {}", self.plugin()));
        }
        if self.checkout_kind() == Checkout::App {
            return None;
        }
        let branch = self
            .git_ref
            .as_ref()
            .map_or_else(String::new, |r| format!("--branch {r} "));
        Some(format!(
            "git clone --depth 1 {branch}{CLONE_URL} {}",
            self.checkout
        ))
    }

    /// `~/.nomo/plugin/bin/<engine> setup <leg>[ args]`.
    fn leg_line(&self, leg: &str, args: &[String]) -> String {
        let mut line = format!("{} setup {leg}", self.engine());
        for a in args {
            line.push(' ');
            line.push_str(a);
        }
        line
    }

    fn cursor_args(&self) -> Vec<String> {
        self.approvals
            .map_or_default(|a| vec!["--approvals".to_owned(), a.word().to_owned()])
    }

    /// "updates ~/.nomo, then" for a git checkout; the app's copy is the app's to update.
    fn refresh_words(&self) -> String {
        if self.from.is_none() && self.checkout_kind() == Checkout::App {
            String::new()
        } else {
            format!("updates {}, then ", self.checkout)
        }
    }

    /// The plan lines for `agent`. A two-space prefix marks a line to TYPE.
    pub fn plan(&self, agent: AgentId) -> std::borrow::Cow<'_, [String]> {
        let status = self.status(agent);
        if let Some(lines) = &status.lines {
            return std::borrow::Cow::Borrowed(lines);
        }
        let fresh = |leg_args: Vec<String>, leg: &str| -> Vec<String> {
            self.checkout_step()
                .into_iter()
                .chain(std::iter::once(self.leg_line(leg, &leg_args)))
                .collect()
        };
        let lines = match agent {
            AgentId::Claude => vec![
                format!("claude plugin marketplace add {REPO}"),
                "claude plugin marketplace update nomo".to_owned(),
                "claude plugin install nomo-cc@nomo -y".to_owned(),
            ],
            AgentId::Codex => vec![
                format!("codex plugin marketplace add {REPO}"),
                "codex plugin add nomo@nomo".to_owned(),
            ],
            AgentId::OpenCode => fresh(Vec::new(), "opencode-install"),
            AgentId::Cursor if status.installed.yes() => vec![format!(
                "already installed — {}refreshes hooks.json and the /nomo-* skills{}",
                self.refresh_words(),
                self.approvals
                    .map_or_else(String::new, |a| format!(" (phone approvals {})", a.word()))
            )],
            AgentId::Cursor => fresh(self.cursor_args(), "cursor-install"),
            AgentId::Antigravity if status.installed.yes() => vec![format!(
                "already installed — {}refreshes hooks.json",
                self.refresh_words()
            )],
            AgentId::Antigravity => fresh(Vec::new(), "antigravity-install"),
            AgentId::Devin if status.installed == Installed::DevinPlugin => {
                vec![DEVIN_PLUGIN_ROW.to_owned()]
            }
            AgentId::Devin if status.installed.yes() => vec![format!(
                "already installed — {}refreshes config.json",
                self.refresh_words()
            )],
            AgentId::Devin => fresh(Vec::new(), "devin-install"),
            AgentId::Muse if status.installed.yes() => vec![format!(
                "already installed — {}refreshes settings.json",
                self.refresh_words()
            )],
            AgentId::Muse => fresh(Vec::new(), "muse-install"),
        };
        std::borrow::Cow::Owned(lines)
    }

    /// What is left AFTER the install, as whole sentences for the numbered "What's left" list. No pairing step
    /// in any of them: one pairing covers every agent.
    pub fn next(&self, agent: AgentId) -> Vec<String> {
        let status = self.status(agent);
        match agent {
            AgentId::Claude if status.installed.yes() => {
                vec![format!(
                    "Run `{}`, then restart Claude Code.",
                    claude_plugin_command("update", &status.installed)
                )]
            }
            AgentId::Claude => vec!["Restart Claude Code so Nomo's hooks load.".to_owned()],
            // The /hooks step is Codex's own safety gate; nothing here can pre-approve it.
            AgentId::Codex if status.installed.yes() => {
                if status
                    .lines
                    .as_ref()
                    .is_some_and(|l| l.iter().any(|x| x.starts_with("  ")))
                {
                    vec!["Run the Codex command above, then restart Codex.".to_owned()]
                } else {
                    Vec::new() // read live from a local marketplace: nothing to run
                }
            }
            AgentId::Codex => vec!["Restart Codex, then type /hooks in it and trust the Nomo entries (Nomo stays off until you do).".to_owned()],
            // Plugins load once at server start, and so does the pairing.
            AgentId::OpenCode => {
                vec!["Restart OpenCode (it loads Nomo only when it starts).".to_owned()]
            }
            AgentId::Cursor => {
                let mut steps = vec![
                    "Restart Cursor (and any open cursor-agent) so it re-reads hooks.json."
                        .to_owned(),
                ];
                if self.approvals == Some(OnOff::On) {
                    steps.push("Phone approvals are on. They need Cursor's Run Everything mode: turn it on in Cursor's settings, or Cursor asks again on this computer after you tap Allow.".to_owned());
                }
                steps
            }
            AgentId::Antigravity => vec!["Restart Antigravity (and any open agy).".to_owned()],
            AgentId::Devin if status.installed == Installed::DevinPlugin => Vec::new(),
            AgentId::Devin => vec!["Restart devin (and Devin Desktop).".to_owned()],
            AgentId::Muse => vec![
                "Restart muse. Its sessions show up once your iPhone has Nomo 2.5.10 or newer."
                    .to_owned(),
            ],
        }
    }

    /// The in-agent pair command, printed only when no installed copy can run `nomo pair`.
    pub fn pair_hint(&self, agent: AgentId) -> &'static str {
        match agent {
            AgentId::Claude => "/nomo-cc:pair in Claude Code",
            AgentId::Codex => "$nomo-pair in Codex",
            AgentId::OpenCode => "/nomo-pair in OpenCode",
            AgentId::Cursor => "/nomo-pair in Cursor",
            AgentId::Antigravity => "/nomo-pair in Antigravity",
            AgentId::Devin if self.status(agent).installed == Installed::DevinPlugin => {
                "/nomo:pair in devin"
            }
            AgentId::Devin => "/nomo-pair in devin",
            AgentId::Muse => "nomo pair in a terminal",
        }
    }

    /// Fill the status cache ONCE, before anything is rendered: the picker repaints the plan on every keypress.
    /// Only OpenCode costs a round-trip, and only when it already has an updater to ask (read-only, so even
    /// `--dry-run` asks: showing what the real run would do is the dry run's whole point).
    pub fn preflight(&mut self, selected: &[AgentId], explicit: bool) {
        for agent in ALL {
            let installed = self.installed(agent);
            if let Some(s) = self.status.get_mut(agent.index()) {
                *s = Status {
                    installed,
                    lines: None,
                };
            }
        }
        if self.status(AgentId::Claude).installed.yes() {
            let update = claude_plugin_command("update", &self.status(AgentId::Claude).installed);
            self.set_lines(
                AgentId::Claude,
                vec![
                    "already installed — update it yourself with:".to_owned(),
                    format!("  {update}"),
                ],
            );
        }
        // THE CODEX GATE: the marketplace's source_type says whether an update is a command at all. Three
        // answers, not two: an UNKNOWN type must not borrow local's explanation.
        if let Installed::Marketplace(name) = &self.status(AgentId::Codex).installed {
            let lines = match codex_marketplace_source_type(&self.home, name).as_deref() {
                Some("git") => vec![
                    "already installed — update it yourself with:".to_owned(),
                    format!("  codex plugin marketplace upgrade {name}"),
                ],
                Some("local") => vec![
                    "already installed — Codex reads this one live from a local marketplace, so pulling that".to_owned(),
                    "checkout is the whole update and there is no Codex command to run".to_owned(),
                ],
                _ => vec!["already installed".to_owned()],
            };
            self.set_lines(AgentId::Codex, lines);
        }
        // A caller who named their agents never sees the OpenCode row and owes nobody a network call. The app's
        // copy has no git to ask.
        let oc_installed = self.status(AgentId::OpenCode).installed.yes();
        if !oc_installed
            || self.git_ref.is_some()
            || self.from.is_some()
            || self.checkout_kind() != Checkout::Git
            || (explicit && !selected.contains(&AgentId::OpenCode))
        {
            return;
        }
        self.say(&self.dim(&format!("  checking {} for updates…", self.checkout)));
        // The updater's READ-ONLY half (--dry-run): its own words are the row, so the plan preview and
        // /nomo-update never describe the same state in two sentences.
        let out = std::process::Command::new(self.engine())
            .args(["opencode-update", "--global", "--dry-run"])
            .current_dir(&self.home)
            .stdin(std::process::Stdio::null())
            .output()
            .map_or_default(|o| {
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
                .trim()
                .to_owned()
            });
        let lines = if out.is_empty() {
            vec![format!("could not check {} for updates", self.checkout)]
        } else {
            out.split('\n').map(str::to_owned).collect()
        };
        self.set_lines(AgentId::OpenCode, lines);
    }

    fn set_lines(&mut self, agent: AgentId, lines: Vec<String>) {
        if let Some(s) = self.status.get_mut(agent.index()) {
            s.lines = Some(lines);
        }
    }

    /// An agent that owns its own updates: say what the plan row said, run nothing.
    fn show_update(&self, lines: &[String]) {
        for l in lines {
            if l.starts_with("  ") {
                self.say(&format!("    {}", self.bold(l.trim())));
            } else {
                self.say(&format!("  {}", self.dim(l)));
            }
        }
    }

    /// Install (or update) one agent.
    ///
    /// # Errors
    ///
    /// The step that failed, and what to run by hand.
    pub fn install(&self, agent: AgentId) -> Result<Done, Failure> {
        match agent {
            AgentId::Claude => self.install_claude(),
            AgentId::Codex => self.install_codex(),
            AgentId::OpenCode => self.install_opencode(),
            AgentId::Cursor => self.install_leg(agent, "Cursor", &self.cursor_args()),
            AgentId::Antigravity => self.install_leg(agent, "Antigravity", &[]),
            AgentId::Devin => {
                if self.status(agent).installed == Installed::DevinPlugin {
                    self.show_update(&[DEVIN_PLUGIN_ROW.to_owned()]);
                    return Ok(Done::AlreadyInstalled { update: None });
                }
                self.install_leg(agent, "Devin", &[])
            }
            AgentId::Muse => self.install_leg(agent, "Muse Code", &[]),
        }
    }

    fn install_claude(&self) -> Result<Done, Failure> {
        let done = self.install_claude_plugin()?;
        if cfg!(windows) && !self.dry {
            self.claude_version_note();
        }
        Ok(done)
    }

    /// Claude Code older than [`CLAUDE_EXEC_FORM`] drops a hook's `args` (PR #122). On macOS and Linux the
    /// launcher then runs `cc-status`, so status keeps working; on Windows `nomo-hook.exe` starts with no entry
    /// and Nomo stays silent. Said there, never blocking: an unknown version says nothing.
    fn claude_version_note(&self) {
        let Ok(program) = claude_program(&process_env) else {
            return;
        };
        let Some(version) = super::flow::probe_version(&program) else {
            return;
        };
        if predates_exec_form(&version) {
            let [a, b, c] = CLAUDE_EXEC_FORM;
            self.say(&format!(
                "  {} Claude Code {} is older than {a}.{b}.{c}, so on Windows Nomo's hooks stay silent.",
                self.bold("Warning:"),
                version.split_whitespace().next().unwrap_or_default()
            ));
            self.say("  Update it (`claude update`), then restart Claude Code.");
        }
    }

    fn install_claude_plugin(&self) -> Result<Done, Failure> {
        if self.status(AgentId::Claude).installed.yes() {
            if let Some(lines) = &self.status(AgentId::Claude).lines {
                self.show_update(lines);
            }
            return Ok(Done::AlreadyInstalled {
                update: Some(claude_plugin_command(
                    "update",
                    &self.status(AgentId::Claude).installed,
                )),
            });
        }
        let by_hand =
            format!("    /plugin marketplace add {REPO}\n    /plugin install nomo-cc@nomo");
        let program = match claude_program(&process_env) {
            Ok(program) => program,
            // Windows: npm's `claude.cmd` needs cmd.exe, which Nomo never starts; its native exe is used instead.
            Err(true) => {
                return Err(Failure::new(
                    "npm's claude.cmd is on PATH, but no native claude.exe behind it (Nomo never runs a .cmd: it needs a command shell)",
                    format!(
                        "Update Claude Code (npm install -g @anthropic-ai/claude-code@latest: 2.1.113 and newer\nship claude.exe; a postinstall that did not run leaves a placeholder), or from inside\nClaude Code run:\n{by_hand}"
                    ),
                ));
            }
            Err(false) => {
                let missing = if cfg!(windows) {
                    "no claude.exe on PATH"
                } else {
                    "`claude` is not on PATH"
                };
                return Err(Failure::new(
                    missing,
                    format!(
                        "Install the Claude Code CLI, or from inside Claude Code run:\n{by_hand}"
                    ),
                ));
            }
        };
        // Claude Code clones its marketplace with Git; without one it fails with its own English line (NOM-400).
        let path = Self::path_for_git("Claude Code")?;
        let opts = RunOpts {
            path: path.as_deref(),
            ..RunOpts::default()
        };
        // `marketplace update`: `add` keeps a marketplace already added at whatever it last fetched, so without
        // it an old `nomo` marketplace installs an old plugin. -y on install: REQUIRED whenever stdin/stdout is
        // not a TTY, which is exactly the CI shape.
        let fail = [
            strings(&["plugin", "marketplace", "add", REPO]),
            strings(&["plugin", "marketplace", "update", "nomo"]),
            strings(&["plugin", "install", "nomo-cc@nomo", "-y"]),
        ]
        .iter()
        .find_map(|args| self.run(&program, args, opts));
        match fail {
            Some(error) => Err(Failure::new(
                error,
                format!("Run that command by hand, or from inside Claude Code:\n{by_hand}"),
            )),
            None => Ok(Done::Installed),
        }
    }

    fn install_codex(&self) -> Result<Done, Failure> {
        let status = self.status(AgentId::Codex);
        if status.installed.yes() {
            let lines = status.lines.as_deref().unwrap_or_default();
            self.show_update(lines);
            let update = lines
                .iter()
                .find(|l| l.starts_with("  "))
                .map(|l| l.trim().to_owned());
            return Ok(Done::AlreadyInstalled { update });
        }
        if !Self::has_program("codex") {
            return Err(Failure::new(
                "`codex` is not on PATH",
                format!(
                    "Install the Codex CLI (>= 0.142), then run:\n    codex plugin marketplace add {REPO}\n    codex plugin add nomo@nomo"
                ),
            ));
        }
        // Codex clones a Git marketplace with Git too (a sparse checkout).
        let path = Self::path_for_git("Codex")?;
        let opts = RunOpts {
            path: path.as_deref(),
            ..RunOpts::default()
        };
        let fail = self
            .run(
                "codex",
                &strings(&["plugin", "marketplace", "add", REPO]),
                opts,
            )
            .or_else(|| self.run("codex", &strings(&["plugin", "add", "nomo@nomo"]), opts));
        match fail {
            Some(error) => Err(Failure::new(
                error,
                "Run that command by hand. Codex >= 0.142 is required for `codex plugin`.",
            )),
            None => Ok(Done::Installed),
        }
    }

    fn install_opencode(&self) -> Result<Done, Failure> {
        let installed = self.status(AgentId::OpenCode).installed.yes();
        // --ref is a re-PIN (install-time behaviour: it detaches deliberately, and the update path refuses a
        // detached checkout precisely so it can never undo one), so it keeps the clone/pin leg. A git checkout
        // without a ref hands off to the checkout's own updater.
        if self.git_ref.is_none()
            && self.from.is_none()
            && installed
            && self.checkout_kind() == Checkout::Git
        {
            let fail = self.run(
                &self.engine(),
                &strings(&["opencode-update", "--global"]),
                RunOpts {
                    cwd: Some(&self.home),
                    ..RunOpts::default()
                },
            );
            return match fail {
                Some(error) => Err(Failure::new(
                    error,
                    format!(
                        "The updater prints what it refused to do and the command to run by hand.\n    git -C {} status",
                        self.checkout
                    ),
                )),
                None => Ok(Done::Updated),
            };
        }
        let leg_cmd = self.leg_line("opencode-install", &[]);
        self.prepare_checkout("OpenCode", "opencode-install")?;
        let fail = self.run(
            &self.engine(),
            &strings(&["setup", "opencode-install"]),
            RunOpts::default(),
        );
        match fail {
            Some(error) => Err(Failure::new(
                error,
                format!(
                    "The installer prints what it refused to do. A same-named file it did not write?\n    {leg_cmd} --force"
                ),
            )),
            None if installed => Ok(Done::Updated),
            None => Ok(Done::Installed),
        }
    }

    /// Cursor, Antigravity, Devin, Muse Code: the checkout, then its own leg.
    fn install_leg(&self, agent: AgentId, label: &str, args: &[String]) -> Result<Done, Failure> {
        let leg = agent.leg().unwrap_or_default();
        self.prepare_checkout(label, leg)?;
        let mut full = strings(&["setup", leg]);
        full.extend_from_slice(args);
        match self.run(&self.engine(), &full, RunOpts::default()) {
            Some(error) => Err(Failure::new(
                error,
                format!(
                    "The installer's own line above says what it refused and why. Fix that and re-run;\n    {}",
                    self.leg_line(leg, args)
                ),
            )),
            None if self.status(agent).installed.yes() => Ok(Done::Updated),
            None => Ok(Done::Installed),
        }
    }

    /// `~/.nomo` ready, and its engine able to run `nomo setup`.
    fn prepare_checkout(&self, label: &str, leg: &str) -> Result<(), Failure> {
        self.ensure_checkout(label, leg)?;
        if self.dry {
            return Ok(());
        }
        let engine = self.engine();
        // Never "delete ~/.nomo": the fresh clone of the default branch would be just as old (npm publishes
        // before main moves), and the hooks it held would be gone.
        let missing_hint = |what: &str| match (&self.git_ref, self.checkout_kind()) {
            (Some(r), _) => format!(
                "Does `{r}` have {label} support? Refs before 2.5.8 have no `nomo setup`{what}."
            ),
            (None, super::ctx::Checkout::App) => {
                "Reinstall the Nomo app, then open it again.".to_owned()
            }
            (None, _) => format!(
                "The published Nomo on GitHub is older than this installer ({}). Try again later, or\npin this version:\n    {} --ref v{}",
                self.version, self.cmd, self.version
            ),
        };
        if super::ctx::engine_name().is_none() {
            return Err(Failure::new(
                super::commands::no_engine_line(),
                "Nomo runs on macOS (Apple silicon and Intel) and Linux (x86_64, arm64).",
            ));
        }
        if !Path::new(&engine).exists() {
            return Err(Failure::new(
                format!("{engine} is missing from the checkout"),
                missing_hint(""),
            ));
        }
        // A 2.5.5/2.5.6 engine has no `setup`, and an unknown entry exits 0 in silence: that would read as an
        // install. Ask it first.
        if !super::engine_has_setup(Path::new(&engine)) {
            return Err(Failure::new(
                format!("{engine} has no `nomo setup` (the checkout is older than 2.5.8)"),
                missing_hint(" yet"),
            ));
        }
        Ok(())
    }

    /// The uninstall of a checkout agent, IN-PROCESS: removal needs no checkout (each leg removes what it wrote,
    /// for any checkout), so it works even after `~/.nomo` is gone. Returns a failure line, or `None`.
    pub fn uninstall_leg(&self, agent: AgentId) -> Option<String> {
        let leg = agent.leg()?;
        let line = format!("nomo setup {leg} --uninstall");
        if self.dry {
            self.say(&format!("  {} {line}", self.dim("would run:")));
            return None;
        }
        self.say(&format!("  {} {line}", self.dim("$")));
        let args = ["--uninstall".to_owned()];
        let code = match agent {
            AgentId::Cursor => super::cursor::main(self.out, "", &args),
            AgentId::Antigravity => super::antigravity::main(self.out, "", &args),
            AgentId::Devin => super::devin::main(self.out, "", &args),
            AgentId::Muse => super::muse::main(self.out, "", &args),
            _ => 0,
        };
        (code != 0).then(|| format!("{line}\n  exited {code}"))
    }
}

/// The first Claude Code that runs a hook's `args` (exec form, `plugin/hooks/hooks.json` since NOM-333).
const CLAUDE_EXEC_FORM: [u64; 3] = [2, 1, 139];

/// Is `claude --version`'s answer (`2.1.341 (Claude Code)`) older than [`CLAUDE_EXEC_FORM`]? An answer that is
/// not a version reads as no.
fn predates_exec_form(answer: &str) -> bool {
    let parts: Option<Vec<u64>> = answer
        .split_whitespace()
        .next()
        .map(|v| {
            v.split(['.', '-', '+'])
                .take(3)
                .map(|n| n.parse().ok())
                .collect()
        })
        .and_then(|v: Vec<Option<u64>>| v.into_iter().collect());
    match parts.as_deref() {
        Some([a, b, c]) => [*a, *b, *c] < CLAUDE_EXEC_FORM,
        _ => false,
    }
}

const DEVIN_PLUGIN_ROW: &str =
    "already installed as a Devin plugin (devin plugins) — nothing to install here";

pub fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::fs;

    /// npm's layout (BS-AG-815 runs it on Windows): the native exe behind a `claude.cmd`, never the placeholder
    /// the package ships before its postinstall, and a `claude.cmd` alone says so.
    #[test]
    fn npms_native_claude_is_found_behind_its_cmd_shim() {
        let dir = TestDir::new("npm-claude");
        let none = dir.path().join("none");
        let shim_only = dir.path().join("shim only");
        let npm = dir.path().join("npm");
        for d in [&none, &shim_only, &npm] {
            std::fs::create_dir_all(d.join("node_modules/@anthropic-ai/claude-code/bin")).unwrap();
        }
        let exe = |d: &Path| {
            [
                "node_modules",
                "@anthropic-ai",
                "claude-code",
                "bin",
                "claude.exe",
            ]
            .iter()
            .fold(d.to_path_buf(), |p, part| p.join(part))
        };
        std::fs::write(shim_only.join("claude.cmd"), "@echo off\r\n").unwrap();
        std::fs::write(
            exe(&shim_only),
            "echo \"Error: claude native binary not installed.\" >&2\n",
        )
        .unwrap();
        std::fs::write(npm.join("claude.cmd"), "@echo off\r\n").unwrap();
        std::fs::write(exe(&npm), b"MZ\x90\x00").unwrap();
        assert_eq!(npm_native_claude(vec![none.clone()]), Err(false));
        assert_eq!(npm_native_claude(vec![none, shim_only.clone()]), Err(true));
        let found = exe(&npm).to_string_lossy().into_owned();
        assert_eq!(npm_native_claude(vec![shim_only, npm]), Ok(found));
    }

    /// The exec-form floor: below 2.1.139 warns, from it on (and anything that is not a version) does not.
    #[test]
    fn claude_versions_before_exec_form_are_told_apart() {
        for old in ["2.1.138 (Claude Code)", "2.0.999", "1.9.0", "2.1.0-beta"] {
            assert!(predates_exec_form(old), "{old}");
        }
        for new in [
            "2.1.139 (Claude Code)",
            "2.1.341 (Claude Code)",
            "3.0.0",
            "",
            "Claude Code",
            "2.1",
            "x.y.z",
        ] {
            assert!(!predates_exec_form(new), "{new}");
        }
    }

    #[test]
    fn codex_source_type_reads_both_spellings_and_only_its_section() {
        let dir = TestDir::new("codex-src");
        let home = dir.path().to_string_lossy().into_owned();
        let _ = fs::create_dir_all(format!("{home}/.codex"));
        let _ = fs::write(
            format!("{home}/.codex/config.toml"),
            "[marketplaces.other]\nsource_type = \"git\"\n[marketplaces.\"my nomo\"]\nsource_type  =  \"local\"\n[marketplaces.nomo]\nx = 1\nsource_type=\"git\" # c\n",
        );
        assert_eq!(
            codex_marketplace_source_type(&home, "my nomo").as_deref(),
            Some("local")
        );
        assert_eq!(
            codex_marketplace_source_type(&home, "nomo").as_deref(),
            Some("git")
        );
        assert_eq!(codex_marketplace_source_type(&home, "none"), None);
    }
}
