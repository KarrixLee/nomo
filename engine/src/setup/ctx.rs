//! What one `nomo setup` run knows: its flags, where things live, how it prints, and the plumbing every part
//! shares (running a program, a read-only git query, program lookups).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::agents::{AgentId, Failure, Status};
use super::out::Out;
use super::style::Style;
use crate::base::paths::{home_text, process_env};
use crate::base::program::find_program;
use crate::base::version::PLUGIN_VERSION;

pub const REPO: &str = "KarrixLee/nomo";
pub const CLONE_URL: &str = "https://github.com/KarrixLee/nomo.git";
/// The file that marks `~/.nomo` as the Nomo app's copy (filled by `--from`), not a git checkout.
pub const APP_MARK: &str = ".nomo-app";

/// The engine file a plugin folder ships for this computer (`bin/<this>`), or `None` for a system Nomo builds
/// no engine for.
pub const fn engine_name() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("nomo-darwin")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("nomo-linux-x86_64")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("nomo-linux-aarch64")
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        Some("nomo-windows-x86_64.exe")
    } else {
        None
    }
}

/// How `~/.nomo` is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checkout {
    Missing,
    /// A git checkout (whose origin is checked before anything pulls it).
    Git,
    /// The Nomo app's copy ([`APP_MARK`]): refreshed by the app (`--from`), never pulled.
    App,
    /// Something else: never touched.
    Other,
}

/// The Nomo app's plugin copy that `~/.nomo` is filled from (instead of git).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppCopy {
    /// `--from <folder>`: a plugin folder (the Mac app's `Contents/Resources/plugin`).
    Dir(String),
    /// `--from-engine`: the copy built into this engine (`engine_copy`, NOM-378): Nomo Desktop's runs on Windows.
    Engine,
}

impl std::fmt::Display for AppCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppCopy::Dir(dir) => f.write_str(dir),
            AppCopy::Engine => f.write_str("the plugin built into this engine"),
        }
    }
}

/// `--approvals on|off` (Cursor only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnOff {
    On,
    Off,
}

impl OnOff {
    pub const fn word(self) -> &'static str {
        match self {
            OnOff::On => "on",
            OnOff::Off => "off",
        }
    }
}

/// One run.
#[derive(Debug)]
pub struct Ctx {
    pub out: Out,
    pub style: Style,
    pub dry: bool,
    /// `--ref`: pins the `~/.nomo` checkout to a branch or tag.
    pub git_ref: Option<String>,
    pub approvals: Option<OnOff>,
    /// `--from <plugin folder>` or `--from-engine`: fill `~/.nomo` from the Nomo app's own copy instead of git.
    pub from: Option<AppCopy>,
    /// `--sha256 <engine>,<companion>`: what the Windows installer checks its two bundled files against
    /// (`windows::expected_hashes`), in place of the npx bootstrap's `NOMO_AI_SHA256`.
    pub hashes: Option<String>,
    pub home: String,
    /// `~/.nomo`.
    pub checkout: String,
    /// `npx nomo-ai` when this run came through npm, `bunx nomo-ai` through bun, else [`crate::commands::NOMO_AI`].
    pub runner: &'static str,
    /// The name this was run as: `nomo` or `nomo-ai` (the bootstrap says which, `NOMO_AI_INVOKED`).
    pub invoked: &'static str,
    /// How the help names commands: `nomo` when run as it or when ours is on PATH, else the runner.
    pub cmd: String,
    pub version: &'static str,
    pub status: Vec<Status>,
    pub sigint: Sigint,
    /// `--from` already copied in this run: the next checkout agent uses that copy.
    pub filled: std::cell::Cell<bool>,
    /// The setup lock's wait ran out in this run: the next checkout agent fails at once, without a second wait.
    pub lock_lost: std::cell::Cell<bool>,
}

impl Ctx {
    pub fn new(out: Out) -> Self {
        let home = home_text(&process_env);
        // The package manager that ran this, when it says; else the one this platform's docs name.
        let ua = process_env("npm_config_user_agent").unwrap_or_default();
        let runner = if ua.starts_with("npm/") {
            "npx nomo-ai"
        } else if ua.starts_with("bun/") {
            "bunx nomo-ai"
        } else {
            crate::commands::NOMO_AI
        };
        // Set by our own bootstrap (bin/nomo-ai.mjs), with NOMO_AI_RUNTIME and the NOMO_AI_*SHA256 sums.
        let invoked = if process_env("NOMO_AI_INVOKED").as_deref() == Some("nomo") {
            "nomo"
        } else {
            "nomo-ai"
        };
        let mut ctx = Self {
            out,
            style: Style {
                color: super::style::color_wanted(out.json()),
            },
            dry: false,
            git_ref: None,
            approvals: None,
            from: None,
            hashes: None,
            checkout: format!("{home}/.nomo"),
            home,
            runner,
            invoked,
            cmd: String::new(),
            version: PLUGIN_VERSION,
            status: super::agents::ALL
                .iter()
                .map(|_| Status::default())
                .collect(),
            sigint: Sigint::default(),
            filled: std::cell::Cell::new(false),
            lock_lost: std::cell::Cell::new(false),
        };
        let short = super::commands::short_command_state(&ctx);
        ctx.cmd = if invoked == "nomo" || short.usable() {
            "nomo".to_owned()
        } else {
            runner.to_owned()
        };
        ctx
    }

    pub fn say(&self, line: &str) {
        self.out.say(line);
    }
    pub fn err(&self, line: &str) {
        self.out.err(line);
    }
    pub fn bold(&self, s: &str) -> String {
        self.style.bold(s)
    }
    pub fn dim(&self, s: &str) -> String {
        self.style.dim(s)
    }

    pub fn status(&self, agent: AgentId) -> &Status {
        // ALL has one status per agent, so the index is always there.
        self.status
            .get(agent.index())
            .unwrap_or(&super::agents::NO_STATUS)
    }

    /// Is `name` a program [`find_program`] finds (an absolute `PATH` entry, then the install folders: the
    /// Nomo app and the Windows installer run setup with a minimal `PATH`, NOM-341)? Setup runs the same one.
    pub fn has_program(name: &str) -> bool {
        find_program(name, &process_env).is_ok()
    }

    /// The folder of a Git that works here, or `None` (NOM-400): Claude Code and Codex clone their marketplace
    /// with it, and `~/.nomo` is a clone. Checked BEFORE their step, not read from their error, whose English
    /// wording is theirs to change. [`find_program`] also looks in Git for Windows' install folders, so a Git
    /// installed after Nomo Desktop started (its `PATH` is from before) is found; see [`path_with`].
    pub fn git_folder() -> Option<PathBuf> {
        let git = find_program("git", &process_env).ok()?;
        #[cfg(target_os = "macos")]
        if git == Path::new("/usr/bin/git") && !apple_git_installed() {
            return None;
        }
        git.parent().map(Path::to_path_buf)
    }

    /// For a leg whose agent runs Git itself (Claude Code, Codex): the `PATH` to hand it ([`path_with`]; `None`
    /// keeps this process's).
    ///
    /// # Errors
    ///
    /// No Git that works here: [`Failure::needs_git`], naming `who`.
    pub fn path_for_git(who: &str) -> Result<Option<OsString>, Failure> {
        let git = Self::git_folder().ok_or_else(|| Failure::needs_git(who))?;
        Ok(path_with(&git))
    }

    pub fn exists(path: &str) -> bool {
        Path::new(path).exists()
    }

    /// `$XDG_CONFIG_HOME` or `~/.config`.
    pub fn config_home(&self) -> std::path::PathBuf {
        process_env("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map_or_else(|| Path::new(&self.home).join(".config"), Into::into)
    }

    /// The state folder (`NOMO_CC_DIR`, else `~/.config/cc-status`).
    pub fn cc_dir(&self) -> String {
        process_env("NOMO_CC_DIR")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| format!("{}/.config/cc-status", self.home))
    }

    /// Record that this version is setting up agents ([`crate::base::paths::StatePaths::desktop_setup`]), so
    /// Nomo Desktop's first launch leaves them to this run. Not fatal: without it, the first launch sets up the
    /// detected agents once more (an install that is already there is kept as it is).
    pub fn mark_agents_set_up(&self) {
        let paths = crate::base::paths::StatePaths::at(self.cc_dir());
        if let Err(e) = crate::desktop::agents::write_marker(&paths, self.version) {
            self.err(&format!(
                "nomo-ai: could not record {}: {e}",
                paths.desktop_setup().display()
            ));
        }
    }

    /// `~/.nomo/plugin`.
    pub fn plugin(&self) -> String {
        format!("{}/plugin", self.checkout)
    }

    /// The checkout's own engine (`~/.nomo/plugin/bin/<this computer's>`), which runs its legs.
    pub fn engine(&self) -> String {
        format!(
            "{}/bin/{}",
            self.plugin(),
            engine_name().unwrap_or("nomo-unsupported")
        )
    }

    pub fn checkout_kind(&self) -> Checkout {
        let at = |p: &str| Path::new(&format!("{}/{p}", self.checkout)).exists();
        if at(".git") {
            Checkout::Git
        } else if at(APP_MARK) {
            Checkout::App
        } else if Self::exists(&self.checkout) {
            Checkout::Other
        } else {
            Checkout::Missing
        }
    }

    /// A step failed if it returns a message. The child's output reaches the user unfiltered (in `--json`
    /// mode on stderr), because it is usually the real explanation.
    pub fn run(&self, cmd: &str, args: &[String], opts: RunOpts<'_>) -> Option<String> {
        let line = std::iter::once(cmd)
            .chain(args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        if self.dry {
            self.say(&format!("  {} {line}", self.dim("would run:")));
            return None;
        }
        self.say(&format!("  {} {line}", self.dim("$")));
        let program = if cmd.contains(['/', '\\']) {
            Ok(std::path::PathBuf::from(cmd))
        } else {
            find_program(cmd, &process_env)
        };
        let program = match program {
            Ok(p) => p,
            Err(e) => return Some(format!("{line}\n  {cmd}: {e}")),
        };
        let mut command = Command::new(program);
        command.args(args);
        if let Some(dir) = opts.cwd {
            command.current_dir(dir);
        }
        if let Some(path) = opts.path {
            command.env("PATH", path);
        }
        if opts.quiet {
            command.stdout(Stdio::null()).stderr(Stdio::null());
        } else {
            command.stdout(self.out.child_stdout());
        }
        match command.status() {
            Err(e) => Some(format!("{line}\n  {e}")),
            Ok(s) if s.success() => None,
            Ok(s) => Some(format!("{line}\n  exited {}", exit_text(s))),
        }
    }

    /// A read-only git query inside `~/.nomo`: its trimmed stdout, empty on any failure. Every caller reads
    /// "could not tell" as "not the thing I asked about", the safe reading.
    pub fn git(&self, args: &[&str]) -> String {
        let Ok(git) = find_program("git", &process_env) else {
            return String::new();
        };
        Command::new(git)
            .arg("-C")
            .arg(&self.checkout)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_or_default(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    }
}

/// `exited <code>`, or the signal for a child a signal stopped.
pub fn exit_text(s: std::process::ExitStatus) -> String {
    if let Some(code) = s.code() {
        return code.to_string();
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(sig) = s.signal() {
            return format!("on signal {}", signal_name(sig));
        }
    }
    "on a signal".to_owned()
}

#[cfg(unix)]
fn signal_name(sig: i32) -> String {
    match sig {
        libc::SIGINT => "SIGINT".to_owned(),
        libc::SIGTERM => "SIGTERM".to_owned(),
        libc::SIGKILL => "SIGKILL".to_owned(),
        libc::SIGHUP => "SIGHUP".to_owned(),
        libc::SIGSEGV => "SIGSEGV".to_owned(),
        libc::SIGABRT => "SIGABRT".to_owned(),
        other => other.to_string(),
    }
}

/// Ctrl-C for the whole run (installed once, never removed: signal-hook cannot hand a signal back to its
/// default). Normally a SIGINT ends the run with 130, as the default action would; while the picker owns the
/// terminal (raw mode, which must be put back first) or while `nomo pair` waits for a scan (Ctrl-C stops the
/// pairing, not the installer), it is only noted.
#[derive(Debug, Default)]
pub struct Sigint {
    exits: std::sync::Arc<std::sync::atomic::AtomicBool>,
    seen: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Sigint {
    pub fn install() -> Self {
        let me = Self::default();
        me.exits.store(true, std::sync::atomic::Ordering::Relaxed);
        #[cfg(unix)]
        {
            let _ = signal_hook::flag::register_conditional_shutdown(
                signal_hook::consts::SIGINT,
                130,
                std::sync::Arc::clone(&me.exits),
            );
            let _ = signal_hook::flag::register(
                signal_hook::consts::SIGINT,
                std::sync::Arc::clone(&me.seen),
            );
        }
        me
    }

    /// Note SIGINT instead of exiting, until the guard drops.
    pub fn hold(&self) -> SigintHold<'_> {
        self.seen.store(false, std::sync::atomic::Ordering::Relaxed);
        self.exits
            .store(false, std::sync::atomic::Ordering::Relaxed);
        SigintHold(self)
    }

    /// Like [`Self::hold`], for a step that must not be cut in half (the `~/.nomo` swap): a Ctrl-C during it
    /// is acted on once it is done, when the guard drops (exit 130, as the default action would have).
    pub fn defer(&self) -> SigintDefer<'_> {
        SigintDefer(self.hold())
    }

    /// Did a SIGINT arrive since [`Self::hold`]?
    pub fn seen(&self) -> bool {
        self.seen.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// See [`Sigint::hold`].
#[derive(Debug)]
pub struct SigintHold<'a>(&'a Sigint);

impl Drop for SigintHold<'_> {
    fn drop(&mut self) {
        self.0
            .exits
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// See [`Sigint::defer`].
#[derive(Debug)]
pub struct SigintDefer<'a>(SigintHold<'a>);

impl Drop for SigintDefer<'_> {
    fn drop(&mut self) {
        if self.0.0.seen() {
            std::process::exit(130);
        }
    }
}

/// How [`Ctx::run`] starts a child.
#[derive(Debug, Default, Clone, Copy)]
pub struct RunOpts<'a> {
    pub cwd: Option<&'a str>,
    /// Its output is noise (the short command's package manager): thrown away.
    pub quiet: bool,
    /// The child's `PATH`, when it is not this process's ([`path_with`]).
    pub path: Option<&'a OsStr>,
}

/// macOS: `/usr/bin/git` is only a stand-in until Apple's command line tools (or Xcode) are there, and fails
/// until then. `xcode-select -p` names the active developer folder without the install prompt running git would
/// show; its `usr/bin/git` must be there too (tools deleted by hand leave the setting behind). Not covered by
/// the spec suite: its sandbox always finds a git of its own first.
#[cfg(target_os = "macos")]
fn apple_git_installed() -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(out) = Command::new("/usr/bin/xcode-select")
        .arg("-p")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    let dir = Path::new(OsStr::from_bytes(out.stdout.trim_ascii_end()));
    out.status.success() && dir.is_absolute() && dir.join("usr/bin/git").is_file()
}

/// This process's `PATH` with `dir` added at the end, for an agent that looks up Git itself; `None` leaves the
/// child's `PATH` as it is: `PATH` already holds `dir`, or cannot be read (unset, or not UTF-8: never replaced by
/// a guess). Git for Windows adds its folder to `PATH` for programs started AFTER it, so Nomo Desktop, running
/// since sign-in, hands the old one on: without this, "Try again" after installing Git would fail the same way
/// (NOM-400). At the end, so nothing the user's own `PATH` picks changes.
fn path_with(dir: &Path) -> Option<OsString> {
    path_with_in(process_env("PATH").as_deref().map(OsStr::new), dir)
}

fn path_with_in(path: Option<&OsStr>, dir: &Path) -> Option<OsString> {
    let path = path?;
    if std::env::split_paths(path).any(|entry| entry == dir) {
        return None;
    }
    // An empty entry means the current folder (security review F3, `base/program.rs`): dropped, never handed on.
    let entries = std::env::split_paths(path).filter(|entry| !entry.as_os_str().is_empty());
    // Only a folder holding the separator (or a quote, on Windows) cannot be joined: Claude Code then says why.
    std::env::join_paths(entries.chain(std::iter::once(dir.to_path_buf()))).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Git found outside `PATH` (installed after Nomo Desktop started) goes at its end; one already there adds nothing.
    #[test]
    fn path_with_adds_gits_folder_once_at_the_end() {
        let (a, b, git) = if cfg!(windows) {
            (r"C:\a", r"C:\b", r"C:\Program Files\Git\cmd")
        } else {
            ("/a", "/b", "/opt/git/bin")
        };
        let path = std::env::join_paths([a, b]).unwrap();
        let joined = path_with_in(Some(&path), Path::new(git)).unwrap();
        assert_eq!(
            std::env::split_paths(&joined).collect::<Vec<_>>(),
            [a, b, git].map(PathBuf::from)
        );
        assert_eq!(path_with_in(Some(&joined), Path::new(git)), None);
        assert_eq!(path_with_in(Some(&path), Path::new(b)), None);
    }

    /// An empty `PATH`, or an empty entry in one, never reaches the child: it would mean the current folder.
    /// An unreadable `PATH` (unset, not UTF-8) is left alone rather than replaced by Git's folder alone.
    #[test]
    fn path_with_drops_empty_entries_and_leaves_an_unreadable_path_alone() {
        let (a, git) = if cfg!(windows) {
            (r"C:\a", r"C:\Program Files\Git\cmd")
        } else {
            ("/a", "/opt/git/bin")
        };
        let git_only = path_with_in(Some(OsStr::new("")), Path::new(git)).unwrap();
        assert_eq!(git_only, OsStr::new(git));
        let sep = if cfg!(windows) { ";" } else { ":" };
        let gappy = format!("{sep}{a}{sep}{sep}");
        let joined = path_with_in(Some(OsStr::new(&gappy)), Path::new(git)).unwrap();
        assert_eq!(
            std::env::split_paths(&joined).collect::<Vec<_>>(),
            [a, git].map(PathBuf::from)
        );
        assert_eq!(path_with_in(None, Path::new(git)), None);
    }
}
