//! "Open on Mac": bring the macOS window showing a given process's terminal to the front
//! (`core/terminal-focus.ts`, AD-112..119).
//!
//! The agent-AGNOSTIC half of the phone's `focus-terminal` command. WHICH process is a session's
//! interactive TUI is agent-specific (the adapters' locate step); everything here works off a pid.
//!
//! How a pid becomes a window:
//!   0. if herdr owns the pty (the pid or an ancestor IS a herdr process), the pane list — not the tty —
//!      is the correlation key, so that branch is taken FIRST and the tty is never consulted;
//!   1. the pid's controlling tty (`ttys004` → `/dev/ttys004`), which the DESKTOP agent apps (Claude,
//!      Codex, OpenCode) are exempt from for the same reason herdr is: their windows run with no tty;
//!   2. the OWNING terminal application, from the pid's ancestor chain's argv;
//!   3. Terminal.app and iTerm2 get an `AppleScript` that selects the tab/session whose `tty` is that
//!      device path; everything else — and a tty scan that matches nothing — merely ACTIVATES the owning
//!      app. Coarse, but it can never raise the WRONG terminal window: a user who asked for their
//!      session must not be dumped into someone else's.
//!
//! Contract: never fails loudly; a refusal is always a typed [`FocusOutcome`]. macOS Automation (TCC)
//! gates the very first osascript: a denial (-1743) surfaces as `osascript-failed` and the command
//! no-ops until the user grants permission.
//!
//! NO TRACE LINES. TypeScript's `FocusDeps.trace` sink is never wired in production (the helper's drain
//! does not pass it), so the only line an outcome produces is the drain's own `focus-terminal` trace,
//! written by the caller. Not adding one here is deliberate parity.
//!
//! How the helper drives it: the command drain (M6) builds a [`FocusContext`] from the record, then runs
//! [`focus_terminal`] with a [`SystemHost`] under `tokio::task::spawn_blocking` (it spawns `osascript`
//! and `herdr` and waits up to 4 s each) and maps the [`FocusOutcome`] onto its trace line.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::base::json::from_json_text;
use crate::base::jsstr::{is_js_line_terminator, is_js_whitespace, js_trim};
use crate::base::procs::{self, Pid};
use crate::base::seams::Seams;
use crate::session::SessionId;
use crate::session::record::Record;

/// Hard ceiling on ANY osascript run: `AppleScript` can block indefinitely (a modal dialog, a hung
/// terminal app, the TCC consent prompt itself), and this runs off the helper's sweep loop.
const OSASCRIPT_TIMEOUT: Duration = Duration::from_millis(4000);
const HERDR_TIMEOUT: Duration = Duration::from_millis(4000);
/// A child's stdout past this is not an answer we can trust (a pane list is a few KB).
const CHILD_OUTPUT_LIMIT: usize = 1024 * 1024;

/// How the window was raised (`FocusVia`). `TerminalApp`/`Iterm2` mean the EXACT tab/session for that
/// tty was selected; `AppActivate` means only the owning application was brought forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusVia {
    TerminalApp,
    Iterm2,
    AppActivate,
    Herdr,
}

impl FocusVia {
    pub const fn as_str(self) -> &'static str {
        match self {
            FocusVia::TerminalApp => "terminal-app",
            FocusVia::Iterm2 => "iterm2",
            FocusVia::AppActivate => "app-activate",
            FocusVia::Herdr => "herdr",
        }
    }
}

/// How a herdr focus ended (`HerdrFocusReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HerdrReason {
    /// The tab was focused and its one host app activated.
    HerdrFocused,
    /// The tab was focused but no single host app could be named (no attached client, or several).
    FocusedDetached,
}

impl HerdrReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            HerdrReason::HerdrFocused => "herdr-focused",
            HerdrReason::FocusedDetached => "focused-detached",
        }
    }
}

/// Why nothing was focused (`FocusFailure`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusFailure {
    /// The pid holds no real controlling terminal (dead, or a headless/daemon process).
    NoTty,
    /// Not macOS, or no known terminal application owns the pid.
    Unsupported,
    /// The `AppleScript` bridge failed: a denied TCC permission (-1743), a timeout, or a refused event.
    OsascriptFailed,
    /// No herdr pane (or several) correlates with the session.
    HerdrAmbiguous,
    /// `herdr pane list` / `herdr tab focus` failed, or answered something unusable.
    HerdrCliFailed,
}

impl FocusFailure {
    pub const fn as_str(self) -> &'static str {
        match self {
            FocusFailure::NoTty => "no-tty",
            FocusFailure::Unsupported => "unsupported",
            FocusFailure::OsascriptFailed => "osascript-failed",
            FocusFailure::HerdrAmbiguous => "herdr-ambiguous",
            FocusFailure::HerdrCliFailed => "herdr-cli-failed",
        }
    }
}

/// The result of one focus (`FocusResult`). Maps 1:1 onto the helper's `FocusResult`: `Focused { via:
/// via.as_str(), reason: reason.map(as_str) }` / `Failed { reason: failure.as_str() }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusOutcome {
    Focused {
        via: FocusVia,
        reason: Option<HerdrReason>,
    },
    Failed(FocusFailure),
}

/// What herdr correlation needs from the session (`FocusContext`), owned so it can move into
/// `spawn_blocking`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusContext {
    /// The record's agent literal as written (a newer install may stamp one this build does not know;
    /// the exact-id correlation still works for it, and it simply has no fuzzy signal).
    pub agent: String,
    /// The agent's OWN session id, which herdr publishes per pane as `agent_session.value`.
    pub session_id: String,
    /// `record.title` when it is a string.
    pub title: Option<String>,
    /// `record.origin.cwd` when it is a non-empty string.
    pub origin_cwd: Option<String>,
}

impl FocusContext {
    pub fn from_record(agent: &str, session_id: &SessionId, record: &Record) -> Self {
        FocusContext {
            agent: agent.to_owned(),
            session_id: session_id.as_str().to_owned(),
            title: record.title().map(str::to_owned),
            origin_cwd: record
                .origin()
                .and_then(|o| o.get("cwd"))
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
                .map(str::to_owned),
        }
    }
}

/// The two programs focus runs, by name from an absolute `PATH` entry (the behaviour suite puts fakes there,
/// which is why `osascript` is not pinned to `/usr/bin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Osascript,
    Herdr,
}

impl Program {
    pub const fn name(self) -> &'static str {
        match self {
            Program::Osascript => "osascript",
            Program::Herdr => "herdr",
        }
    }
    const fn timeout(self) -> Duration {
        match self {
            Program::Osascript => OSASCRIPT_TIMEOUT,
            Program::Herdr => HERDR_TIMEOUT,
        }
    }
}

/// Why a child run produced no answer. Every one is the same refusal to the caller.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("could not start the program")]
    Spawn,
    #[error("timed out")]
    Timeout,
    #[error("exited unsuccessfully")]
    Failed,
    #[error("stdout over {CHILD_OUTPUT_LIMIT} bytes")]
    TooLarge,
}

/// The ONE seam between focus and the machine: process facts and the two external programs. The
/// production [`SystemHost`] reads the kernel and spawns real children; unit tests pass a fake, so no
/// test ever runs a real `osascript` or `herdr`.
pub trait FocusHost {
    /// `platform() === "darwin"`.
    fn is_macos(&self) -> bool;
    /// `pidAncestors(pid, 12)`.
    fn ancestors(&self, pid: Pid) -> Vec<Pid>;
    /// `pidCommand(pid)`: the command line, untagged.
    fn command(&self, pid: Pid) -> Option<String>;
    /// The controlling tty as `ps -o tty=` prints it (`ttys004`), `None` when there is none.
    fn tty(&self, pid: Pid) -> Option<String>;
    /// Every process's command line (`ps -axo pid=,args=`), scoped to the suite's tagged processes.
    fn command_table(&self) -> Vec<(Pid, String)>;
    /// Run `program args…` with its timeout; `Ok(stdout)` only on a zero exit.
    ///
    /// # Errors
    ///
    /// Any [`RunError`].
    fn run(&self, program: Program, args: &[&str]) -> Result<String, RunError>;
}

/// The production host: the kernel's process facts (`base::procs`) and real children.
#[derive(Debug, Clone)]
pub struct SystemHost {
    macos: bool,
    proc_tag: Option<String>,
}

impl SystemHost {
    /// `NOMO_TEST_PLATFORM` overrides the build target; `NOMO_TEST_PROC_TAG` scopes the table scan.
    pub fn new(seams: &Seams) -> Self {
        SystemHost {
            macos: seams
                .test_platform
                .as_deref()
                .map_or(cfg!(target_os = "macos"), |p| p == "darwin"),
            proc_tag: seams.proc_tag.clone(),
        }
    }

    fn untag<'c>(&self, command: &'c str) -> Option<&'c str> {
        match &self.proc_tag {
            Some(tag) => command
                .strip_prefix(tag.as_str())
                .and_then(|r| r.strip_prefix(' ')),
            None => Some(command),
        }
    }
}

impl FocusHost for SystemHost {
    fn is_macos(&self) -> bool {
        self.macos
    }
    fn ancestors(&self, pid: Pid) -> Vec<Pid> {
        procs::ancestors(pid, procs::ANCESTOR_DEPTH)
    }
    fn command(&self, pid: Pid) -> Option<String> {
        let command = procs::command_line(pid)?;
        // A single process's command line loses the tag when it has one, and is kept whole otherwise.
        let untagged = self.untag(&command).unwrap_or(&command);
        Some(untagged.to_owned()).filter(|c| !c.is_empty())
    }
    fn tty(&self, pid: Pid) -> Option<String> {
        procs::tty_name(procs::process(pid)?.tty?)
    }
    fn command_table(&self) -> Vec<(Pid, String)> {
        // Under the suite's tag a whole-table scan sees ONLY the tagged processes, tag removed.
        procs::all_command_lines()
            .into_iter()
            .filter_map(|(pid, line)| {
                let untagged = self.untag(&line)?;
                Some((pid, untagged.to_owned()))
            })
            .collect()
    }
    fn run(&self, program: Program, args: &[&str]) -> Result<String, RunError> {
        // Resolved on an absolute PATH entry (plan D86); a missing program is a spawn failure, as before.
        let path =
            crate::base::program::find_program(program.name(), &crate::base::paths::process_env)
                .map_err(|_| RunError::Spawn)?;
        run_child(&path, args, program.timeout())
    }
}

/// Spawn `program` (an absolute path), no shell, stdin and stderr closed; read at most
/// [`CHILD_OUTPUT_LIMIT`] bytes of stdout; give up after `timeout` with SIGTERM (`execFile`'s `timeout`).
fn run_child(
    program: &std::path::Path,
    args: &[&str],
    timeout: Duration,
) -> Result<String, RunError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| RunError::Spawn)?;
    let pid = Pid(child.id());
    let stdout = child.stdout.take();
    let (tx, rx) = mpsc::channel();
    // The reader only reads; THIS thread is the child's one waiter (see the timeout arm).
    // ponytail: a child that leaves a grandchild holding its stdout keeps this thread alive until that
    // grandchild exits; bounded by such grandchildren, which neither osascript nor herdr spawns.
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let read = stdout.map(|s| {
            let mut s = s;
            let ok = (&mut s)
                .take(CHILD_OUTPUT_LIMIT as u64 + 1)
                .read_to_end(&mut out)
                .is_ok();
            // Drain the rest so the child is never blocked on a full pipe.
            let _ = std::io::copy(&mut s, &mut std::io::sink());
            ok
        });
        let _ = tx.send((read, out));
    });
    let deadline = Instant::now() + timeout;
    let finished = rx
        .recv_timeout(timeout)
        .ok()
        .and_then(|(read, out)| exit_status_by(&mut child, deadline).map(|s| (read, s, out)));
    match finished {
        Some((Some(true), Ok(status), out)) if status.success() => {
            if out.len() > CHILD_OUTPUT_LIMIT {
                return Err(RunError::TooLarge);
            }
            Ok(String::from_utf8_lossy(&out).into_owned())
        }
        Some(_) => Err(RunError::Failed),
        None => {
            // Unreaped: nothing but this thread waits on the child, and it has not, so the pid is still
            // the child's (a zombie at worst), never a recycled stranger's (NOM-264: the reader used to
            // reap it, and a timeout landing between its wait and its answer signalled a reaped pid).
            procs::terminate(pid);
            // Reaped off this thread, so a child that ignores SIGTERM costs a thread, never a zombie.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Err(RunError::Timeout)
        }
    }
}

/// The child's exit status once its stdout has closed: osascript and herdr exit as they close it, so a
/// short poll until `deadline`; `None` while it is still running at the deadline.
fn exit_status_by(
    child: &mut std::process::Child,
    deadline: Instant,
) -> Option<std::io::Result<std::process::ExitStatus>> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(Ok(status)),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            Ok(None) => return None,
            Err(e) => return Some(Err(e)),
        }
    }
}

// --- herdr ---------------------------------------------------------------------------------------------

/// `command.trim().split(/\s+/)`.
fn command_tokens(command: &str) -> impl Iterator<Item = &str> {
    js_trim(command)
        .split(is_js_whitespace)
        .filter(|t| !t.is_empty())
}

/// The first token, one leading and one trailing quote stripped, is `herdr` or ends in `/herdr`.
fn is_herdr_command(command: &str) -> bool {
    let Some(first) = command_tokens(command).next() else {
        return false;
    };
    let exe = first.strip_prefix(['\'', '"']).unwrap_or(first);
    let exe = exe.strip_suffix(['\'', '"']).unwrap_or(exe);
    exe == "herdr" || exe.ends_with("/herdr")
}

fn is_herdr_server(command: &str) -> bool {
    is_herdr_command(command) && command_tokens(command).skip(1).any(|t| t == "server")
}

/// Whether `pid` or any ancestor IS a herdr process — whether herdr's daemon owns this pty. A dead pid
/// has no readable ancestry and no command, so it can never answer true (no stale record raised onto a
/// live pane).
pub fn ancestry_contains_herdr(pid: Pid, host: &impl FocusHost) -> bool {
    std::iter::once(pid)
        .chain(host.ancestors(pid))
        .any(|p| host.command(p).is_some_and(|c| is_herdr_command(&c)))
}

/// `agent_session.agent ?? context.agent`, as a three-way fact.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SessionAgent {
    /// Absent or null (or no `agent_session` object): the context's own agent.
    Unstated,
    Is(String),
    /// Present but not a string: never equal to an agent literal.
    Other,
}

/// One pane of `herdr pane list`, typed at the boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrPane {
    agent: String,
    /// `agent_session.value` when it is a string.
    session_value: Option<String>,
    session_agent: SessionAgent,
    working: bool,
    cwd: Option<String>,
    title: Option<String>,
    /// The tab to focus; checked against `^[A-Za-z0-9:]+$` before it reaches the command line.
    pub tab_id: String,
}

impl HerdrPane {
    fn from_value(v: &Value) -> Option<Self> {
        let o = v.as_object()?;
        let text = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
        let (session_value, session_agent) = match o.get("agent_session") {
            Some(Value::Object(s)) => (
                s.get("value").and_then(Value::as_str).map(str::to_owned),
                match s.get("agent") {
                    None | Some(Value::Null) => SessionAgent::Unstated,
                    Some(Value::String(a)) => SessionAgent::Is(a.clone()),
                    Some(_) => SessionAgent::Other,
                },
            ),
            _ => (None, SessionAgent::Unstated),
        };
        Some(HerdrPane {
            agent: text("agent")?,
            tab_id: text("tab_id")?,
            session_value,
            session_agent,
            working: o.get("agent_status").and_then(Value::as_str) == Some("working"),
            cwd: text("cwd"),
            title: text("terminal_title_stripped"),
        })
    }
}

/// `herdr pane list` stdout → its panes (`result.panes`, entries with a string `agent` and `tab_id`), or
/// `None` when it is not that shape (→ `herdr-cli-failed`). Fuzzed (`herdr_panes`).
pub fn parse_herdr_panes(stdout: &str) -> Option<Vec<HerdrPane>> {
    let mut scratch = None;
    let parsed: Value = from_json_text(stdout, &mut scratch)?;
    let panes = parsed.get("result")?.get("panes")?.as_array()?;
    Some(panes.iter().filter_map(HerdrPane::from_value).collect())
}

/// Records are occasionally fitted with a trailing ellipsis (`…` or `...`); only that explicit marker
/// enables prefix matching (`/^(.*?)(?:…|\.{3})$/`, whose `.` stops at line terminators), and the
/// prefix must be non-empty.
fn record_title_matches_pane(record_title: Option<&str>, pane_title: Option<&str>) -> bool {
    let (Some(record), Some(pane)) = (record_title, pane_title) else {
        return false;
    };
    if record == pane {
        return true;
    }
    let prefix = record
        .strip_suffix('\u{2026}')
        .or_else(|| record.strip_suffix("..."));
    prefix
        .is_some_and(|p| !p.is_empty() && !p.contains(is_js_line_terminator) && pane.starts_with(p))
}

/// The per-agent fuzzy signal, used only when no pane carries the exact session id. Claude: the pane's
/// stripped title vs the record title. Codex: exact `origin.cwd` equality. Every other agent (OpenCode
/// included: its sessions never own a herdr pane) has NO fuzzy signal — the correlation refuses rather
/// than borrowing another agent's rule (an OpenCode record once correlated to a CODEX pane by cwd).
fn fuzzy_signal(pane: &HerdrPane, ctx: &FocusContext) -> bool {
    match ctx.agent.as_str() {
        "claude" => record_title_matches_pane(ctx.title.as_deref(), pane.title.as_deref()),
        "codex" => ctx
            .origin_cwd
            .as_deref()
            .is_some_and(|cwd| pane.cwd.as_deref() == Some(cwd)),
        _ => false,
    }
}

/// `correlateHerdrPane`: the EXACT signal first — herdr publishes the agent's own session id on the
/// pane, so the id the command named is ground truth (title correlation failed for every pane still
/// showing its default title, field report 2026-08-14). Cross-agent is refused even on an id hit, and a
/// duplicated id is ambiguous. Then the fuzzy signal, where `agent_status === "working"` may break a tie
/// but never introduce a pane. `None` = ambiguous.
pub fn correlate_herdr_pane<'p>(
    ctx: &FocusContext,
    panes: &'p [HerdrPane],
) -> Option<&'p HerdrPane> {
    let by_id: Vec<&HerdrPane> = panes
        .iter()
        .filter(|p| {
            p.agent == ctx.agent
                && p.session_value.as_deref() == Some(ctx.session_id.as_str())
                && match &p.session_agent {
                    SessionAgent::Unstated => true,
                    SessionAgent::Is(a) => *a == ctx.agent,
                    SessionAgent::Other => false,
                }
        })
        .collect();
    if !by_id.is_empty() {
        return single(&by_id);
    }
    let mut candidates: Vec<&HerdrPane> = panes
        .iter()
        .filter(|p| p.agent == ctx.agent && fuzzy_signal(p, ctx))
        .collect();
    if candidates.len() > 1 && candidates.iter().any(|p| p.working) {
        candidates.retain(|p| p.working);
    }
    single(&candidates)
}

fn single<'p>(panes: &[&'p HerdrPane]) -> Option<&'p HerdrPane> {
    match panes {
        [only] => Some(only),
        _ => None,
    }
}

fn is_herdr_tab_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b':')
}

fn focus_herdr(context: Option<&FocusContext>, host: &impl FocusHost) -> FocusOutcome {
    let failed = FocusOutcome::Failed;
    let Some(context) = context else {
        return failed(FocusFailure::HerdrAmbiguous);
    };
    let Some(panes) = host
        .run(Program::Herdr, &["pane", "list"])
        .ok()
        .and_then(|out| parse_herdr_panes(&out))
    else {
        return failed(FocusFailure::HerdrCliFailed);
    };
    let Some(pane) = correlate_herdr_pane(context, &panes) else {
        return failed(FocusFailure::HerdrAmbiguous);
    };
    if !is_herdr_tab_id(&pane.tab_id) {
        return failed(FocusFailure::HerdrCliFailed);
    }
    // Output may be JSON or plain text across herdr versions; exit zero is the contract.
    if host
        .run(Program::Herdr, &["tab", "focus", &pane.tab_id])
        .is_err()
    {
        return failed(FocusFailure::HerdrCliFailed);
    }
    // The host app of the attached herdr CLIENTS (a real tty, a herdr argv, not the server). Several
    // clients in one app are fine; distinct host apps are not — activating one would be a guess.
    let mut apps: Vec<&'static TerminalApp> = Vec::new();
    for (client, command) in host.command_table() {
        if !is_herdr_command(&command) || is_herdr_server(&command) {
            continue;
        }
        if !host.tty(client).is_some_and(|t| procs::is_real_tty(&t)) {
            continue;
        }
        if let Some(owner) = owning_terminal_app(client, host)
            && !apps.iter().any(|a| a.bundle_id == owner.bundle_id)
        {
            apps.push(owner);
        }
    }
    let [app] = apps.as_slice() else {
        return FocusOutcome::Focused {
            via: FocusVia::Herdr,
            reason: Some(HerdrReason::FocusedDetached),
        };
    };
    match activate_script(app.bundle_id).map(|s| host.run(Program::Osascript, &["-e", &s])) {
        Some(Ok(_)) => FocusOutcome::Focused {
            via: FocusVia::Herdr,
            reason: Some(HerdrReason::HerdrFocused),
        },
        _ => failed(FocusFailure::OsascriptFailed),
    }
}

// --- owning terminal app -------------------------------------------------------------------------------

/// A terminal emulator (or desktop agent app) recognised from argv and activated by bundle id.
#[derive(Debug)]
pub struct TerminalApp {
    pub id: &'static str,
    /// `CFBundleIdentifier`: `tell application id "…"` binds to the installed copy, wherever it lives.
    pub bundle_id: &'static str,
    matches: fn(&str) -> bool,
    /// A GUI AGENT APP, not an emulator: the process it owns has no controlling terminal at all, and its
    /// window is raised by bundle id without one. Declared on the table so the next such app is one row.
    pub ttyless: bool,
}

/// `(?:^|\/)<name>(?:\s|$)` (JavaScript `\s`): `name` as a whole path component followed by whitespace
/// or the end, at any occurrence.
fn has_program(command: &str, name: &str) -> bool {
    command.match_indices(name).any(|(i, _)| {
        let before_ok = i == 0 || command.as_bytes().get(i - 1) == Some(&b'/');
        let after = command.get(i + name.len()..).unwrap_or("");
        before_ok && after.chars().next().is_none_or(is_js_whitespace)
    })
}

/// The known owners, most specific first. Across processes the NEAREST matching ancestor wins (a real
/// terminal beats an app further up the chain); within one argv the first row wins, which is why the
/// desktop rows sit last.
const TERMINAL_APPS: [TerminalApp; 12] = [
    TerminalApp {
        id: "terminal-app",
        bundle_id: "com.apple.Terminal",
        matches: |c| c.contains("/Terminal.app/"),
        ttyless: false,
    },
    TerminalApp {
        id: "iterm2",
        bundle_id: "com.googlecode.iterm2",
        matches: |c| c.contains("/iTerm.app/") || c.contains("/iTerm2.app/"),
        ttyless: false,
    },
    TerminalApp {
        id: "ghostty",
        bundle_id: "com.mitchellh.ghostty",
        matches: |c| c.contains("/Ghostty.app/") || has_program(c, "ghostty"),
        ttyless: false,
    },
    TerminalApp {
        id: "wezterm",
        bundle_id: "com.github.wez.wezterm",
        matches: |c| {
            c.contains("/WezTerm.app/")
                || has_program(c, "wezterm")
                || has_program(c, "wezterm-gui")
        },
        ttyless: false,
    },
    TerminalApp {
        id: "alacritty",
        bundle_id: "org.alacritty",
        matches: |c| c.contains("/Alacritty.app/") || has_program(c, "alacritty"),
        ttyless: false,
    },
    TerminalApp {
        id: "kitty",
        bundle_id: "net.kovidgoyal.kitty",
        matches: |c| c.contains("/kitty.app/") || has_program(c, "kitty"),
        ttyless: false,
    },
    TerminalApp {
        id: "hyper",
        bundle_id: "co.zeit.hyper",
        matches: |c| c.contains("/Hyper.app/"),
        ttyless: false,
    },
    TerminalApp {
        id: "warp",
        bundle_id: "dev.warp.Warp-Stable",
        matches: |c| c.contains("/Warp.app/"),
        ttyless: false,
    },
    // `Code Helper` is PATH-ANCHORED (`/Code Helper`). Unanchored it matched the OpenCode desktop app's
    // own Electron helper (`…/OpenCode Helper.app/…/OpenCode Helper`) and activated the WRONG APP
    // (observed live 2026-08-19). VS Code's real helper is always `…/Frameworks/Code Helper*.app/…`.
    TerminalApp {
        id: "vscode",
        bundle_id: "com.microsoft.VSCode",
        matches: |c| {
            c.contains("/Visual Studio Code.app/")
                || c.contains("/Code.app/")
                || c.contains("/Code Helper")
        },
        ttyless: false,
    },
    // The Claude desktop app: the bundle path fragment shared by its Electron main and the `disclaimer`
    // launcher, location- and version-agnostic. CASE MATTERS: the bundled binary lives under a lowercase
    // `…/claude-code/<version>/claude.app/…`, which deliberately does NOT match.
    // ponytail: app-activate is the ceiling — nothing raises one conversation inside the window; upgrade
    // path is a deep link that focuses a CC session uuid without mutating it.
    TerminalApp {
        id: "claude-desktop",
        bundle_id: "com.anthropic.claudefordesktop",
        matches: |c| c.contains("/Claude.app/Contents/"),
        ttyless: true,
    },
    // The Codex desktop app, shipped as `ChatGPT.app`. Same ceiling and tty-lessness.
    TerminalApp {
        id: "codex-desktop",
        bundle_id: "com.openai.codex",
        matches: |c| c.contains("/ChatGPT.app/Contents/"),
        ttyless: true,
    },
    // The OpenCode desktop app; the plugin lives in its tty-less node utility process.
    // ponytail: raises the app, not the session's window; upgrade path is an OpenCode deep link.
    TerminalApp {
        id: "opencode-desktop",
        bundle_id: "ai.opencode.desktop",
        matches: |c| c.contains("/OpenCode.app/Contents/"),
        ttyless: true,
    },
];

/// The application owning `pid`: the NEAREST process in `[pid, …ancestors]` whose argv matches a row
/// (a shell in tmux in iTerm resolves to iTerm; a CLI in a terminal launched from a desktop app resolves
/// to the terminal).
pub fn owning_terminal_app(pid: Pid, host: &impl FocusHost) -> Option<&'static TerminalApp> {
    std::iter::once(pid)
        .chain(host.ancestors(pid))
        .find_map(|p| {
            let command = host.command(p).filter(|c| !c.is_empty())?;
            TERMINAL_APPS.iter().find(|a| (a.matches)(&command))
        })
}

// --- tty and AppleScript -------------------------------------------------------------------------------

/// The tty device path `AppleScript` compares against, from what `ps` printed (`ttys004`, a bare `s004`,
/// or an absolute `/dev/…`). `None` unless a real tty of the strict `^/dev/tty[a-z0-9]+$` shape — the
/// shape is what makes interpolating it into an `AppleScript` string literal safe.
pub fn tty_device_path(raw: Option<&str>) -> Option<String> {
    let trimmed = js_trim(raw?);
    if !procs::is_real_tty(trimmed) {
        return None;
    }
    let bare = trimmed.strip_prefix("/dev/").unwrap_or(trimmed);
    let is_short = bare
        .strip_prefix('s')
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
    let path = if is_short {
        format!("/dev/tty{bare}")
    } else {
        format!("/dev/{bare}")
    };
    is_tty_device_path(&path).then_some(path)
}

/// The validator the script builders enforce before interpolating.
pub fn is_tty_device_path(path: &str) -> bool {
    path.strip_prefix("/dev/tty").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

/// Terminal.app: windows → tabs, compare each tab's `tty`, select it, raise its window, activate.
/// `"ok"` on a match, `"none"` when the tty belongs to no open tab. `None` for an unsafe path.
pub fn terminal_app_script(dev_path: &str) -> Option<String> {
    is_tty_device_path(dev_path).then(|| {
        [
            "tell application \"Terminal\"",
            "\trepeat with w in windows",
            "\t\trepeat with t in tabs of w",
            &format!("\t\t\tif tty of t is \"{dev_path}\" then"),
            "\t\t\t\tset selected of t to true",
            "\t\t\t\tset index of w to 1",
            "\t\t\t\tactivate",
            "\t\t\t\treturn \"ok\"",
            "\t\t\tend if",
            "\t\tend repeat",
            "\tend repeat",
            "end tell",
            "return \"none\"",
        ]
        .join("\n")
    })
}

/// iTerm2: windows → tabs → sessions, compare each session's `tty`, select session, tab and window,
/// activate. Same `"ok"`/`"none"` contract. `None` for an unsafe path.
pub fn iterm2_script(dev_path: &str) -> Option<String> {
    is_tty_device_path(dev_path).then(|| {
        [
            "tell application \"iTerm\"",
            "\trepeat with w in windows",
            "\t\trepeat with t in tabs of w",
            "\t\t\trepeat with s in sessions of t",
            &format!("\t\t\t\tif tty of s is \"{dev_path}\" then"),
            "\t\t\t\t\tselect s",
            "\t\t\t\t\tselect t",
            "\t\t\t\t\tselect w",
            "\t\t\t\t\tactivate",
            "\t\t\t\t\treturn \"ok\"",
            "\t\t\t\tend if",
            "\t\t\tend repeat",
            "\t\tend repeat",
            "\tend repeat",
            "end tell",
            "return \"none\"",
        ]
        .join("\n")
    })
}

/// The coarse fallback: bring the owning application forward by bundle id. `None` for an unsafe id
/// (anything outside `[A-Za-z0-9.-]`).
pub fn activate_script(bundle_id: &str) -> Option<String> {
    (!bundle_id.is_empty()
        && bundle_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'))
    .then(|| format!("tell application id \"{bundle_id}\" to activate"))
}

/// `focusTerminalForPid`: bring the macOS terminal window running `pid` to the front. Blocking (it may
/// run `osascript`/`herdr` for up to 4 s each): call it under `spawn_blocking`. `context` is needed only
/// when herdr owns the pty; without it a herdr session is `herdr-ambiguous`.
pub fn focus_terminal(
    pid: Pid,
    context: Option<&FocusContext>,
    host: &impl FocusHost,
) -> FocusOutcome {
    let failed = FocusOutcome::Failed;
    if !host.is_macos() {
        return failed(FocusFailure::Unsupported);
    }
    // herdr FIRST, before the tty gate: its daemon owns the TUI pty, so a session's process can have no
    // controlling tty of its own (a background task hosted by `claude daemon run` reads "??") while its
    // herdr TAB is open and correlatable. Gating on the tty first made "Open on Mac" a silent no-op for
    // exactly that case (field report 2026-08-02).
    if ancestry_contains_herdr(pid, host) {
        return focus_herdr(context, host);
    }
    let dev_path = tty_device_path(host.tty(pid).as_deref());
    let app = owning_terminal_app(pid, host);
    // The tty gate, with the desktop apps' exemption (their windows have no tty at all). For every
    // emulator a tty-less pid owns no window and there is nothing to raise.
    if dev_path.is_none() && !app.is_some_and(|a| a.ttyless) {
        return failed(FocusFailure::NoTty);
    }
    let Some(app) = app else {
        return failed(FocusFailure::Unsupported);
    };
    let osascript = |script: Option<String>| -> Result<String, ()> {
        let script = script.ok_or(())?; // an unsafe script is a refusal, like the TypeScript throw
        host.run(Program::Osascript, &["-e", &script])
            .map_err(|_| ())
    };
    // The two emulators that map a tty to an exact tab/session get the precise treatment.
    if let Some(dev) = dev_path.as_deref() {
        let exact = match app.id {
            "terminal-app" => Some((terminal_app_script(dev), FocusVia::TerminalApp)),
            "iterm2" => Some((iterm2_script(dev), FocusVia::Iterm2)),
            _ => None,
        };
        if let Some((script, via)) = exact {
            match osascript(script) {
                Ok(out) if js_trim(&out) == "ok" => {
                    return FocusOutcome::Focused { via, reason: None };
                }
                // The tty matched no open tab — degrade to activating the app, never a guessed window.
                Ok(_) => {}
                Err(()) => return failed(FocusFailure::OsascriptFailed),
            }
        }
    }
    match osascript(activate_script(app.bundle_id)) {
        Ok(_) => FocusOutcome::Focused {
            via: FocusVia::AppActivate,
            reason: None,
        },
        Err(()) => failed(FocusFailure::OsascriptFailed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// A fake machine: process facts from maps, and scripted program answers. Records every run.
    #[derive(Default)]
    struct Fake {
        linux: bool,
        parents: HashMap<u32, Vec<u32>>,
        argv: HashMap<u32, String>,
        ttys: HashMap<u32, String>,
        table: Vec<(u32, String)>,
        answers: RefCell<Vec<Result<String, ()>>>,
        runs: RefCell<Vec<(Program, Vec<String>)>>,
    }

    impl Fake {
        fn proc(mut self, pid: u32, argv: &str, tty: Option<&str>, ancestors: &[u32]) -> Self {
            self.argv.insert(pid, argv.to_owned());
            if let Some(t) = tty {
                self.ttys.insert(pid, t.to_owned());
            }
            self.parents.insert(pid, ancestors.to_vec());
            self
        }
        fn answer(self, a: Result<&str, ()>) -> Self {
            self.answers.borrow_mut().push(a.map(str::to_owned));
            self
        }
        fn scripts(&self) -> Vec<String> {
            self.runs
                .borrow()
                .iter()
                .filter(|(p, _)| *p == Program::Osascript)
                .map(|(_, a)| a[1].clone())
                .collect()
        }
    }

    impl FocusHost for Fake {
        fn is_macos(&self) -> bool {
            !self.linux
        }
        fn ancestors(&self, pid: Pid) -> Vec<Pid> {
            self.parents
                .get(&pid.0)
                .map_or_else(Vec::new, |v| v.iter().map(|p| Pid(*p)).collect())
        }
        fn command(&self, pid: Pid) -> Option<String> {
            self.argv.get(&pid.0).cloned()
        }
        fn tty(&self, pid: Pid) -> Option<String> {
            self.ttys.get(&pid.0).cloned()
        }
        fn command_table(&self) -> Vec<(Pid, String)> {
            self.table
                .iter()
                .map(|(p, c)| (Pid(*p), c.clone()))
                .collect()
        }
        fn run(&self, program: Program, args: &[&str]) -> Result<String, RunError> {
            self.runs
                .borrow_mut()
                .push((program, args.iter().map(|a| (*a).to_owned()).collect()));
            let mut answers = self.answers.borrow_mut();
            if answers.is_empty() {
                return Err(RunError::Spawn);
            }
            answers.remove(0).map_err(|()| RunError::Failed)
        }
    }

    const TERMINAL: &str = "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal";
    const ITERM: &str = "/Applications/iTerm.app/Contents/MacOS/iTerm2";
    const GHOSTTY: &str = "/Applications/Ghostty.app/Contents/MacOS/ghostty";
    const CLAUDE_APP: &str = "/Applications/Claude.app/Contents/MacOS/Claude";

    fn focused(via: FocusVia) -> FocusOutcome {
        FocusOutcome::Focused { via, reason: None }
    }

    #[test]
    fn vectors() {
        for r in rows("ledger-focus-terminal.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let e = &r["expected"];
            let thrown = || e.get("throws").is_some();
            if name.starts_with("ttyDevicePath validator") {
                assert_eq!(
                    is_tty_device_path(str_at(&r, "/input/path")),
                    e.as_bool().unwrap(),
                    "{name}"
                );
            } else if name.starts_with("ttyDevicePath") {
                assert_eq!(
                    tty_device_path(i["raw"].as_str()).as_deref(),
                    e.as_str(),
                    "{name}"
                );
            } else if name.starts_with("script") {
                let dev = str_at(&r, "/input/devPath");
                let got = if name.contains("iterm2Script") {
                    iterm2_script(dev)
                } else {
                    terminal_app_script(dev)
                };
                if thrown() {
                    assert_eq!(got, None, "{name}");
                } else {
                    assert_eq!(got.as_deref(), e.as_str(), "{name}");
                }
            } else if name.starts_with("activateScript") {
                let got = activate_script(str_at(&r, "/input/bundleId"));
                if thrown() {
                    assert_eq!(got, None, "{name}");
                } else {
                    assert_eq!(got.as_deref(), e.as_str(), "{name}");
                }
            } else if name.starts_with("owningTerminalApp") {
                let mut fake = Fake::default();
                let pid = u32::try_from(i["pid"].as_u64().unwrap()).unwrap();
                let ancestors: Vec<u32> = i["ancestors"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| u32::try_from(v.as_u64().unwrap()).unwrap())
                    .collect();
                fake.parents.insert(pid, ancestors);
                for (k, v) in i["argv"].as_object().unwrap() {
                    fake.argv
                        .insert(k.parse().unwrap(), v.as_str().unwrap().to_owned());
                }
                let got = owning_terminal_app(Pid(pid), &fake);
                match got {
                    None => assert!(e.is_null(), "{name}"),
                    Some(app) => {
                        assert_eq!(app.id, str_at(&r, "/expected/id"), "{name}");
                        assert_eq!(app.bundle_id, str_at(&r, "/expected/bundleId"), "{name}");
                    }
                }
            } else if name.starts_with("correlateHerdrPane") {
                let c = &i["context"];
                let record = Record::parse(&c["record"].to_string()).unwrap();
                let ctx = FocusContext::from_record(
                    c["agent"].as_str().unwrap(),
                    &SessionId::parse(c["sessionId"].as_str().unwrap()).unwrap(),
                    &record,
                );
                let stdout = serde_json::json!({ "result": { "panes": i["panes"] } }).to_string();
                let panes = parse_herdr_panes(&stdout).unwrap();
                let got = correlate_herdr_pane(&ctx, &panes).map(|p| p.tab_id.as_str());
                assert_eq!(got, e.as_str(), "{name}");
            } else {
                panic!("unhandled row {name}");
            }
        }
    }

    #[test]
    fn owner_matching_is_anchored() {
        let owner = |argv: &str| {
            let fake = Fake::default().proc(1, argv, None, &[]);
            owning_terminal_app(Pid(1), &fake).map(|a| a.id)
        };
        // The OpenCode desktop app's Electron helper is not VS Code.
        assert_eq!(
            owner(
                "/Applications/OpenCode.app/Contents/Frameworks/OpenCode Helper.app/Contents/MacOS/OpenCode Helper --utility-sub-type=node.mojom.NodeService"
            ),
            Some("opencode-desktop")
        );
        // The session's own lowercase bundled claude.app is not the desktop app.
        assert_eq!(
            owner(
                "/Users/k/Library/Application Support/Claude/claude-code/2.1.0/claude.app/Contents/MacOS/claude"
            ),
            None
        );
        assert_eq!(
            owner("/opt/homebrew/bin/kitty --single-instance"),
            Some("kitty")
        );
        assert_eq!(owner("wezterm-gui start"), Some("wezterm"));
        assert_eq!(owner("/usr/bin/ghosttyx"), None);
        assert_eq!(owner("myghostty"), None);
        assert_eq!(owner("alacritty\u{a0}-e zsh"), Some("alacritty"));
    }

    #[test]
    fn non_darwin_is_a_no_op() {
        let fake = Fake {
            linux: true,
            ..Fake::default()
        }
        .proc(10, "claude", Some("ttys004"), &[11])
        .proc(11, TERMINAL, None, &[]);
        assert_eq!(
            focus_terminal(Pid(10), None, &fake),
            FocusOutcome::Failed(FocusFailure::Unsupported)
        );
        assert!(fake.runs.borrow().is_empty());
    }

    #[test]
    fn terminal_app_exact_then_none_then_failure() {
        let mk = || {
            Fake::default()
                .proc(10, "claude", Some("ttys004"), &[11, 12])
                .proc(11, "-zsh", None, &[12])
                .proc(12, TERMINAL, None, &[])
        };
        let fake = mk().answer(Ok("ok\n"));
        assert_eq!(
            focus_terminal(Pid(10), None, &fake),
            focused(FocusVia::TerminalApp)
        );
        assert_eq!(
            fake.scripts(),
            [terminal_app_script("/dev/ttys004").unwrap()]
        );

        let fake = mk().answer(Ok("none")).answer(Ok(""));
        assert_eq!(
            focus_terminal(Pid(10), None, &fake),
            focused(FocusVia::AppActivate)
        );
        assert_eq!(
            fake.scripts(),
            [
                terminal_app_script("/dev/ttys004").unwrap(),
                "tell application id \"com.apple.Terminal\" to activate".to_owned()
            ]
        );

        let fake = mk().answer(Err(()));
        assert_eq!(
            focus_terminal(Pid(10), None, &fake),
            FocusOutcome::Failed(FocusFailure::OsascriptFailed)
        );
    }

    #[test]
    fn iterm_session_path_and_unscriptable_emulators() {
        let fake = Fake::default()
            .proc(10, "codex", Some("ttys017"), &[11])
            .proc(11, ITERM, None, &[])
            .answer(Ok("ok"));
        assert_eq!(
            focus_terminal(Pid(10), None, &fake),
            focused(FocusVia::Iterm2)
        );
        assert_eq!(fake.scripts(), [iterm2_script("/dev/ttys017").unwrap()]);

        let fake = Fake::default()
            .proc(10, "codex", Some("ttys017"), &[11])
            .proc(11, GHOSTTY, None, &[])
            .answer(Ok(""));
        assert_eq!(
            focus_terminal(Pid(10), None, &fake),
            focused(FocusVia::AppActivate)
        );
        assert_eq!(
            fake.scripts(),
            ["tell application id \"com.mitchellh.ghostty\" to activate"]
        );
    }

    #[test]
    fn the_tty_gate_and_its_desktop_exemption() {
        // A tty-less pid under an emulator owns no window.
        let fake =
            Fake::default()
                .proc(10, "claude", Some("??"), &[11])
                .proc(11, GHOSTTY, None, &[]);
        assert_eq!(
            focus_terminal(Pid(10), None, &fake),
            FocusOutcome::Failed(FocusFailure::NoTty)
        );
        assert!(fake.runs.borrow().is_empty());
        // Under the desktop app it is raised by bundle id.
        let fake = Fake::default()
            .proc(10, "claude", None, &[11])
            .proc(11, CLAUDE_APP, None, &[])
            .answer(Ok(""));
        assert_eq!(
            focus_terminal(Pid(10), None, &fake),
            focused(FocusVia::AppActivate)
        );
        assert_eq!(
            fake.scripts(),
            ["tell application id \"com.anthropic.claudefordesktop\" to activate"]
        );
        // A real tty with no known owner does nothing at all.
        let fake = Fake::default()
            .proc(10, "claude", Some("ttys004"), &[11])
            .proc(11, "sshd: k", None, &[]);
        assert_eq!(
            focus_terminal(Pid(10), None, &fake),
            FocusOutcome::Failed(FocusFailure::Unsupported)
        );
        assert!(fake.runs.borrow().is_empty());
    }

    fn ctx(agent: &str, session: &str, title: &str) -> FocusContext {
        FocusContext {
            agent: agent.to_owned(),
            session_id: session.to_owned(),
            title: Some(title.to_owned()),
            origin_cwd: Some("/w".to_owned()),
        }
    }

    const PANES: &str = r#"{"result":{"panes":[{"agent":"claude","agent_status":"idle","tab_id":"w2:t8","terminal_title_stripped":"Fix it"}]}}"#;

    fn herdr_machine() -> Fake {
        let mut fake = Fake::default()
            // A daemon-hosted pid with NO controlling tty: herdr is in its ancestry.
            .proc(10, "claude", Some("??"), &[11])
            .proc(11, "/opt/homebrew/bin/herdr server", None, &[])
            // The attached client, in Ghostty.
            .proc(20, "herdr", Some("ttys009"), &[21])
            .proc(21, GHOSTTY, None, &[]);
        fake.table = vec![
            (11, "/opt/homebrew/bin/herdr server".to_owned()),
            (20, "herdr".to_owned()),
        ];
        fake
    }

    #[test]
    fn herdr_is_taken_before_the_tty_gate_and_activates_the_client_host() {
        let fake = herdr_machine()
            .answer(Ok(PANES))
            .answer(Ok(""))
            .answer(Ok(""));
        assert_eq!(
            focus_terminal(Pid(10), Some(&ctx("claude", "s1", "Fix it")), &fake),
            FocusOutcome::Focused {
                via: FocusVia::Herdr,
                reason: Some(HerdrReason::HerdrFocused)
            }
        );
        let runs = fake.runs.borrow();
        assert_eq!(runs[0].1, ["pane", "list"]);
        assert_eq!(runs[1].1, ["tab", "focus", "w2:t8"]);
        assert_eq!(
            runs[2].1[1],
            "tell application id \"com.mitchellh.ghostty\" to activate"
        );
    }

    #[test]
    fn herdr_refusals() {
        let c = ctx("claude", "s1", "Fix it");
        let fail = FocusOutcome::Failed;
        // No context.
        assert_eq!(
            focus_terminal(Pid(10), None, &herdr_machine()),
            fail(FocusFailure::HerdrAmbiguous)
        );
        // Malformed list, a failed list, no match.
        for answer in [Ok("not json"), Ok(r#"{"result":{}}"#), Err(())] {
            let fake = herdr_machine().answer(answer);
            assert_eq!(
                focus_terminal(Pid(10), Some(&c), &fake),
                fail(FocusFailure::HerdrCliFailed)
            );
        }
        let fake = herdr_machine().answer(Ok(PANES));
        assert_eq!(
            focus_terminal(Pid(10), Some(&ctx("claude", "s1", "Other")), &fake),
            fail(FocusFailure::HerdrAmbiguous)
        );
        // An unsafe tab id never reaches the command line.
        let fake = herdr_machine().answer(Ok(
            r#"{"result":{"panes":[{"agent":"claude","tab_id":"w2;rm","terminal_title_stripped":"Fix it"}]}}"#,
        ));
        assert_eq!(
            focus_terminal(Pid(10), Some(&c), &fake),
            fail(FocusFailure::HerdrCliFailed)
        );
        assert_eq!(fake.runs.borrow().len(), 1);
        // A failed tab focus.
        let fake = herdr_machine().answer(Ok(PANES)).answer(Err(()));
        assert_eq!(
            focus_terminal(Pid(10), Some(&c), &fake),
            fail(FocusFailure::HerdrCliFailed)
        );
        // No attached client: the tab is focused, detached.
        let mut fake = herdr_machine().answer(Ok(PANES)).answer(Ok(""));
        fake.table.clear();
        assert_eq!(
            focus_terminal(Pid(10), Some(&c), &fake),
            FocusOutcome::Focused {
                via: FocusVia::Herdr,
                reason: Some(HerdrReason::FocusedDetached)
            }
        );
        // Two clients in two different apps: detached, never a guess.
        let mut fake = herdr_machine()
            .proc(30, "herdr attach", Some("ttys010"), &[31])
            .proc(31, ITERM, None, &[])
            .answer(Ok(PANES))
            .answer(Ok(""));
        fake.table.push((30, "herdr attach".to_owned()));
        assert_eq!(
            focus_terminal(Pid(10), Some(&c), &fake),
            FocusOutcome::Focused {
                via: FocusVia::Herdr,
                reason: Some(HerdrReason::FocusedDetached)
            }
        );
        // The activate failing is an osascript failure.
        let fake = herdr_machine()
            .answer(Ok(PANES))
            .answer(Ok(""))
            .answer(Err(()));
        assert_eq!(
            focus_terminal(Pid(10), Some(&c), &fake),
            fail(FocusFailure::OsascriptFailed)
        );
    }

    #[test]
    fn herdr_command_rules() {
        assert!(is_herdr_command("herdr"));
        assert!(is_herdr_command("  \"/opt/bin/herdr\" attach"));
        assert!(is_herdr_command("'herdr'"));
        assert!(!is_herdr_command("herdrx"));
        assert!(!is_herdr_command("/opt/herdr/bin/claude"));
        assert!(!is_herdr_command(""));
        assert!(is_herdr_server("herdr --x server"));
        assert!(!is_herdr_server("herdr attach"));
    }

    #[test]
    fn ellipsis_rules() {
        let m = |r: &str, p: &str| record_title_matches_pane(Some(r), Some(p));
        assert!(m("Fix", "Fix"));
        assert!(m("Fix the…", "Fix the LAN feed"));
        assert!(m("Fix the...", "Fix the LAN feed"));
        assert!(m("a....", "a.b")); // prefix "a."
        assert!(!m("…", "anything"));
        assert!(!m("Fix", "Fix the LAN feed"));
        assert!(!m("two\nlines…", "two\nlines and more"));
        assert!(!record_title_matches_pane(None, Some("x")));
    }

    #[cfg(unix)] // Windows: focus runs Unix programs, not built yet
    #[test]
    fn the_production_runner() {
        // A real child, never osascript/herdr: `/bin/sh` stands in for the runner's own rules.
        let sh = |script: &str, ms: u64| {
            run_child(
                std::path::Path::new("/bin/sh"),
                &["-c", script],
                Duration::from_millis(ms),
            )
        };
        assert_eq!(sh("echo ok", 4000).unwrap(), "ok\n");
        assert!(matches!(sh("echo ok; exit 3", 4000), Err(RunError::Failed)));
        let started = std::time::Instant::now();
        assert!(matches!(sh("sleep 5", 200), Err(RunError::Timeout)));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(matches!(
            sh("head -c 1100000 /dev/zero", 4000),
            Err(RunError::TooLarge)
        ));
        assert!(matches!(
            run_child(
                std::path::Path::new("/nonexistent/nomo-focus-test"),
                &[],
                Duration::from_millis(100)
            ),
            Err(RunError::Spawn)
        ));
    }
}
