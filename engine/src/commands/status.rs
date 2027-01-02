//! `status-cmd`: the one-glance health readout for the agent → phone bridge (`entries/status-cmd.ts`,
//! with the adapter rows it reads: `sessionsDir`, `sessionMatch`, `hookStampPath`, `hooksNotFiringHint`).
//!
//! IT LEADS WITH THE AGENT THAT ASKED. The launch blocks pass their own agent name as the first argument:
//! machine-wide facts first (they are true whoever asked), then the caller's own section, then the other
//! agents collapsed to one line each. NOT CENSORSHIP, PROPORTION: a genuine misconfiguration in another
//! agent (the Codex double-fire, an untrusted hook set) still prints in full, with its fix; what the
//! collapsed view drops is capability detail that only means something inside that agent. No argument
//! prints every agent in full, in a fixed order (an older command file must not lose information).
//!
//! Interactive command: pure sequential stdout, exit 0 always ("not paired" is information, not an error).
//! Anything healthy costs ONE line; anything broken costs a `!` line naming it plus a `→` line naming the
//! command that fixes it. Nothing prints a checkmark.

use std::path::{Path, PathBuf};

use crate::agents::codex::trust::{self, CodexHooks};
use crate::agents::installer_lines::{self, Installer};
use crate::agents::{Agent, app_gate};
use crate::base::clock::UnixMillis;
use crate::base::config;
use crate::base::fsx;
use crate::base::json::{js_number_text, parse_object};
use crate::base::jsstr::{is_js_whitespace, js_parse_int, js_to_number, js_trim, utf16_prefix};
use crate::base::paths::{
    ANTIGRAVITY_HOOK_MARKER, CODEX_HOOK_MARKER, CURSOR_HOOK_MARKER, DEVIN_HOOK_MARKER, EnvLookup,
    MUSE_HOOK_MARKER, StatePaths, antigravity_config_dir, codex_app_server_socket, codex_home,
    cursor_home, devin_config_dir, muse_config_dir, opencode_stub_paths, opencode_stub_target,
    process_env,
};
use crate::base::procs::{self, Pid};
use crate::base::seams::{OutboxMode, Seams};
use crate::base::tier::{self, Approvals};
use crate::outbox::frame::parse_outbox_name;

use super::{print, terminal_command};

const USAGE: &str = "usage: status [claude|codex|opencode|cursor|antigravity|devin|muse] [--plain] [--check]  — show pairing, delivery and per-agent health (--plain: a few lines in plain words)";

/// The newest session activity may lead the hook stamp by this much and still read healthy (the hook
/// fires slightly after the transcript line lands; the slack absorbs clock skew).
const HOOK_STALE_MS: f64 = 10.0 * 60.0 * 1000.0;
/// Only judge an agent with session activity inside this window: an idle agent's old stamp is normal.
const HOOK_ACTIVITY_WINDOW_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// Value column: top-level rows pad the label to it, an agent's rows indent 2 and pad to it minus 2, so
/// every value on the screen starts in the same column.
const VALUE_COL: usize = 14;

/// The agent-owned files this command greps (hooks.json, config.toml, Devin's config and lock, the
/// OpenCode stub) are a few KB. TypeScript read them whole; a larger file reads as absent (as D27 does for
/// the Codex `config.toml` on the hook path).
const AGENT_FILE_READ_LIMIT: usize = 4 * 1024 * 1024;
/// The session trace is kept near 256 KB by its writers; a larger one reads as no LAN history.
const TRACE_READ_LIMIT: usize = 4 * 1024 * 1024;
/// A session record (only its `agent` key is read).
const RECORD_READ_LIMIT: usize = 16 * 1024 * 1024;
/// The marker files (`last-hook-*`, `last-send`, `watchdog.pid`) hold one short number.
const MARKER_READ_LIMIT: usize = 4096;

/// Per-agent presentation: display name, and the commands THIS reader can type (the prefixes genuinely
/// differ per host, and telling a Codex user to run a Claude slash command is the confusion this exists
/// to end).
#[derive(Debug, Clone, Copy)]
struct Ui {
    name: &'static str,
    pair: &'static str,
    approvals_on: &'static str,
    status: &'static str,
}

const fn ui(agent: Agent) -> Ui {
    match agent {
        Agent::Claude => Ui {
            name: "Claude Code",
            pair: "/nomo-cc:pair",
            approvals_on: "/nomo-cc:approvals on",
            status: "/nomo-cc:status",
        },
        Agent::Codex => Ui {
            name: "Codex",
            pair: "$nomo-pair",
            approvals_on: "$nomo-approvals on",
            status: "$nomo-status",
        },
        Agent::OpenCode => Ui {
            name: "OpenCode",
            pair: "/nomo-pair",
            approvals_on: "/nomo-approvals on",
            status: "/nomo-status",
        },
        // Cursor's /nomo-approvals skill (NOM-289) pauses and resumes the same machine-wide switch.
        Agent::Cursor => Ui {
            name: "Cursor",
            pair: "/nomo-pair",
            approvals_on: "/nomo-approvals on",
            status: "/nomo-status",
        },
        Agent::Antigravity => Ui {
            name: "Antigravity",
            pair: "/nomo-pair",
            approvals_on: "/nomo-approvals on",
            status: "/nomo-status",
        },
        // Devin via `nomo-ai --devin`: the user-level /nomo-* skills. The native plugin's are DEVIN_PLUGIN_UI.
        Agent::Devin => Ui {
            name: "Devin",
            pair: "/nomo-pair",
            approvals_on: "/nomo-approvals on",
            status: "/nomo-status",
        },
        // Muse Code has no Nomo skills: the terminal commands.
        Agent::Muse => Ui {
            name: "Muse Code",
            pair: "nomo pair",
            approvals_on: crate::hold::approvals::typed_command!("approvals on"),
            status: "nomo status muse",
        },
    }
}

/// Devin with the native plugin (and no nomo-ai checkout): the plugin's own /nomo:* skills.
const DEVIN_PLUGIN_UI: Ui = Ui {
    name: "Devin",
    pair: "/nomo:pair",
    approvals_on: "/nomo:approvals on",
    status: "/nomo:status",
};

/// Which files under an agent's sessions dir are its transcripts (`sessionMatch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transcripts {
    /// `*.jsonl` (Claude, Cursor).
    Jsonl,
    /// `rollout-*.jsonl` (Codex).
    Rollout,
    /// Nothing: no transcript directory to date (OpenCode, Antigravity, Devin, Muse), so the not-firing
    /// detector never fires for them.
    None,
}

impl Transcripts {
    #[expect(
        clippy::case_sensitive_file_extension_comparisons,
        reason = "TypeScript's `endsWith(\".jsonl\")` is case-sensitive; an agent writes lowercase"
    )]
    fn matches(self, name: &str) -> bool {
        match self {
            Transcripts::Jsonl => name.ends_with(".jsonl"),
            Transcripts::Rollout => name.starts_with("rollout-") && name.ends_with(".jsonl"),
            Transcripts::None => false,
        }
    }
}

/// `hooksNotFiringHint`, already trimmed (it prints through `hint.trim()`).
const fn not_firing_hint(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => {
            "run /plugin in Claude Code, check the nomo plugin is enabled, then restart Claude Code"
        }
        Agent::Codex => {
            "run /hooks in Codex to re-trust, or reinstall the plugin — known upstream bugs #16430/#30835"
        }
        Agent::OpenCode => {
            "restart OpenCode (it loads the plugin at server start), or check that ~/.config/opencode/plugins/nomo.js still points at this install"
        }
        Agent::Cursor => {
            "run `bunx nomo-ai --cursor` again, then restart Cursor (Settings → Hooks shows what it loaded)"
        }
        Agent::Antigravity => {
            "run `bunx nomo-ai --antigravity` again, then restart Antigravity so it re-reads ~/.gemini/config/hooks.json"
        }
        Agent::Devin => {
            "run `bunx nomo-ai --devin` again, then restart devin (`/hooks` shows what it loaded)"
        }
        Agent::Muse => {
            "run `bunx nomo-ai --muse` again, then restart muse (`/hooks` shows what it loaded)"
        }
    }
}

fn row(label: &str, value: &str) -> String {
    format!("{label:<VALUE_COL$}{value}")
}

fn sub_row(label: &str, value: &str) -> String {
    format!("  {label:<w$}{value}", w = VALUE_COL - 2)
}

/// A continuation line (a `!` problem or its `→` fix) under whichever row it belongs to.
fn cont(text: &str) -> String {
    format!("{:VALUE_COL$}{text}", "")
}

/// A genuine misconfiguration, and the command that fixes it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Problem {
    what: String,
    fix: Option<String>,
}

/// One agent's health, gathered once and rendered two ways: in full for the caller's own agent (or
/// nobody's), collapsed to one line plus its problems for somebody else's.
#[derive(Debug)]
struct AgentReport {
    kind: Agent,
    /// Has this agent left ANY trace here? A Claude-only machine is not told about OpenCode at all.
    present: bool,
    /// OpenCode has no hooks (one resident plugin module), so its liveness row is "Plugin".
    hooks_label: &'static str,
    hooks: String,
    sessions: String,
    session_count: usize,
    /// Capability rows only a reader inside this agent needs; dropped from the collapsed view.
    detail: Vec<(&'static str, String)>,
    /// Rendered in BOTH views.
    problems: Vec<Problem>,
}

fn push_problems(out: &mut Vec<String>, problems: &[Problem]) {
    for p in problems {
        out.push(cont(&format!("! {}", p.what)));
        if let Some(fix) = &p.fix {
            out.push(cont(&format!("→ {fix}")));
        }
    }
}

/// The caller's own agent (or, with no argument, every agent): the full section.
fn render_own(r: &AgentReport, heading: &str, out: &mut Vec<String>) {
    out.push(String::new());
    out.push(heading.to_owned());
    out.push(sub_row(r.hooks_label, &r.hooks));
    out.push(sub_row("Sessions", &r.sessions));
    for (label, value) in &r.detail {
        out.push(sub_row(label, value));
    }
    push_problems(out, &r.problems);
}

/// Somebody else's agent: one line, any problem (never hidden), and where to get the dropped detail.
fn render_other(r: &AgentReport, status_cmd: &str, out: &mut Vec<String>) {
    let ui = ui(r.kind);
    out.push(if r.session_count > 0 {
        sub_row(ui.name, &format!("{} · {}", r.hooks, r.sessions))
    } else {
        sub_row(ui.name, &r.hooks)
    });
    push_problems(out, &r.problems);
    if !r.problems.is_empty() {
        out.push(cont(&format!(
            "→ full detail: run {} inside {}, or {status_cmd}",
            ui.status, ui.name
        )));
    }
}

// ── pure readers ─────────────────────────────────────────────────────────────────────────────────

/// `countCodexHookEvents`: how many hook events in a Codex `hooks.json` register OUR command. Any
/// malformed shape counts 0: a health glance, never a hard parse. The one open-shaped JSON here, read
/// into a `Value` and dropped at once.
fn count_codex_hook_events(raw: &str) -> usize {
    use serde_json::Value;
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return 0;
    };
    let event_values: Vec<&Value> = match parsed.get("hooks") {
        Some(Value::Object(map)) => map.values().collect(),
        // `Object.values` of an array is its elements.
        Some(Value::Array(list)) => list.iter().collect(),
        _ => return 0,
    };
    event_values
        .into_iter()
        .filter_map(Value::as_array)
        .filter(|groups| {
            groups.iter().any(|g| {
                g.get("hooks").and_then(Value::as_array).is_some_and(|hs| {
                    hs.iter().any(|h| {
                        h.get("command")
                            .and_then(Value::as_str)
                            .is_some_and(|c| c.contains(CODEX_HOOK_MARKER))
                    })
                })
            })
        })
        .count()
}

/// The native Codex plugin's state, scraped from `config.toml` by a naive line scan (no TOML parser,
/// tolerant of any shape: a malformed file reads as "not installed").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CodexPlugin {
    /// A `[plugins."nomo@…"]` section is present.
    installed: bool,
    /// Unless that section says `enabled = false`.
    enabled: bool,
    /// `[hooks.state."nomo@…"]` headers: one per trust-reviewed hook, CURRENT OR NOT. A count, never a
    /// verdict: whether Codex runs the hooks is `agents/codex/trust.rs`'s hash check (NOM-290).
    trusted: u32,
    /// `[hooks.state."nomo-cc@…"]` headers: Codex auto-discovers the Claude plugin too; both trusted means
    /// every Codex event runs both plugins' hooks (double-fire).
    cc_trusted: u32,
    /// A `[plugins."nomo-cc@…"]` section says `enabled = false`: Codex never runs its hooks, so its stale
    /// trust entries (left on some Macs) are not a double-fire.
    cc_disabled: bool,
}

const NO_CODEX_PLUGIN: CodexPlugin = CodexPlugin {
    installed: false,
    enabled: true,
    trusted: 0,
    cc_trusted: 0,
    cc_disabled: false,
};

/// `parseCodexPluginState`.
fn parse_codex_plugin_state(toml: &str) -> CodexPlugin {
    let mut state = NO_CODEX_PLUGIN;
    let mut in_plugin_section = false;
    let mut in_cc_section = false;
    for raw in toml.split('\n') {
        let line = js_trim(raw);
        if line.starts_with('[') {
            // A new section header ends the nomo plugin section we may have been scanning.
            in_plugin_section = line.starts_with("[plugins.\"nomo@");
            in_cc_section = line.starts_with("[plugins.\"nomo-cc@");
            if in_plugin_section {
                state.installed = true;
            }
            if line.starts_with("[hooks.state.\"nomo@") {
                state.trusted += 1;
            } else if line.starts_with("[hooks.state.\"nomo-cc@") {
                state.cc_trusted += 1;
            }
            continue;
        }
        if in_plugin_section && let Some(v) = enabled_value(line) {
            state.enabled = v;
        }
        if in_cc_section && let Some(v) = enabled_value(line) {
            state.cc_disabled = !v;
        }
    }
    state
}

/// `/^enabled\s*=\s*(true|false)\b/`.
fn enabled_value(line: &str) -> Option<bool> {
    let rest = line
        .strip_prefix("enabled")?
        .trim_start_matches(is_js_whitespace);
    let rest = rest.strip_prefix('=')?.trim_start_matches(is_js_whitespace);
    let (value, after) = match rest.strip_prefix("true") {
        Some(after) => (true, after),
        None => (false, rest.strip_prefix("false")?),
    };
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    (!after.starts_with(word)).then_some(value)
}

/// A floored, non-negative amount as a whole number.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "floored and clamped at 0 first; f64 → u64 saturates"
)]
fn whole(x: f64) -> u64 {
    x.max(0.0).floor() as u64
}

/// `humanAge`: "12s ago" / "5m ago" / "3h ago" / "2d ago", floored; coarse on purpose.
fn human_age(ms: f64) -> String {
    let s = whole(ms / 1000.0);
    if s < 60 {
        return format!("{s}s ago");
    }
    let m = s / 60;
    if m < 60 {
        return format!("{m}m ago");
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h}h ago");
    }
    format!("{}d ago", h / 24)
}

/// `plainAge`: humanAge's words, for people.
fn plain_age(ms: f64) -> String {
    let m = whole(ms / 60_000.0);
    if m < 1 {
        return "just now".to_owned();
    }
    if m < 60 {
        return format!("{m} min ago");
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h} hour{} ago", if h == 1 { "" } else { "s" });
    }
    let d = h / 24;
    format!("{d} day{} ago", if d == 1 { "" } else { "s" })
}

/// `hooksAppearStale`: recent session activity, and a hook stamp absent or lagging the newest session by
/// more than the grace (0 is the absent sentinel for both).
fn hooks_appear_stale(now: f64, session_mtime: f64, hook_stamp: f64) -> bool {
    if session_mtime <= 0.0 || now - session_mtime > HOOK_ACTIVITY_WINDOW_MS {
        return false;
    }
    hook_stamp <= 0.0 || session_mtime - hook_stamp > HOOK_STALE_MS
}

/// CVE-2026-111497 (brotli decompression): bun below 1.4.4 is flagged, node only on the 22.x line below
/// 22.23.4 (the one fix version verified; other lines get no guess). A WARNING, never a block: hooks keep
/// running on any runtime. Pure (`runtimeFloorWarning`).
fn runtime_floor_warning(name: &str, version: &str) -> Option<Problem> {
    let stripped = version.strip_prefix('v').unwrap_or(version);
    let v: Vec<f64> = stripped
        .split(['.', '+', '-'])
        .take(3)
        .map(js_to_number)
        .collect();
    let &[a, b, c] = v.as_slice() else {
        return None;
    };
    if [a, b, c]
        .iter()
        .any(|n| !n.is_finite() || n.fract().abs() > 0.0)
    {
        return None;
    }
    // Lexicographic "below f" over whole numbers (all finite integers, so `!=` is exact).
    let below = |f: [f64; 3]| {
        if a.total_cmp(&f[0]).is_ne() {
            a < f[0]
        } else if b.total_cmp(&f[1]).is_ne() {
            b < f[1]
        } else {
            c < f[2]
        }
    };
    let what = format!("{name} {version} is affected by CVE-2026-111497 (brotli decompression)");
    let fix = if name == "bun" && below([1.0, 4.0, 4.0]) {
        "upgrade to bun 1.4.4 or newer: bun upgrade"
    } else if name == "node" && a.total_cmp(&22.0).is_eq() && below([22.0, 23.0, 4.0]) {
        "upgrade Node.js to 22.23.4 or newer"
    } else {
        return None;
    };
    Some(Problem {
        what,
        fix: Some(fix.to_owned()),
    })
}

/// THE RUNTIME-ROW SWITCH (the one place it lives). TypeScript reported the JS runtime `run.sh` picked
/// for every hook (the command ran under the same one) and warned on a vulnerable bun/node
/// ([`runtime_floor_warning`]). The Rust engine runs no JS runtime, so there is nothing to report and the
/// `Runtime` row never prints. Whether the row goes for good is the owner's pending decision (ledger D
/// row, NOM-226); bringing it back means returning `Some((name, version))` here, nothing else changes.
fn hook_runtime() -> Option<(&'static str, String)> {
    None
}

/// The `Engine` row (M11, plan 4.1): the binary this status runs on (its real path), the plugin version baked into it, and the first 12 hex digits of its SHA-256:
/// the digest `plugin/bin/SHA256SUMS` publishes for a release, so anyone can tell which build is installed
/// (the Linux files are not signed; the macOS file's signature is checked by macOS itself). An unreadable
/// file still names the path and version. A binary that cannot run never gets here: `run.sh` reports it
/// with its fix.
fn engine_row() -> String {
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;
    // Its real path: the same file whichever link or forwarding file started it.
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .unwrap_or_default();
    let digest = std::fs::File::open(&exe).ok().and_then(|mut f| {
        let mut hasher = Sha256::new();
        let mut buf = [0_u8; 16 * 1024];
        loop {
            match f.read(&mut buf) {
                Ok(0) => break Some(hasher.finalize()),
                Ok(n) => hasher.update(buf.get(..n)?),
                Err(_) => break None,
            }
        }
    });
    let version = crate::base::version::PLUGIN_VERSION;
    match digest {
        Some(digest) => {
            use std::fmt::Write as _;
            let short = digest.iter().take(6).fold(String::new(), |mut s, byte| {
                let _ = write!(s, "{byte:02x}"); // writing to a String cannot fail
                s
            });
            format!("{} {version} (sha256 {short}…)", exe.display())
        }
        None => format!("{} {version}", exe.display()),
    }
}

/// What the LAN leg reports, distilled from `session-trace.log` (`LanTraceSummary`): `(ts, …)`.
#[derive(Debug, Default, Clone, PartialEq)]
struct LanTrace {
    /// Last successful bind: port (as JavaScript prints it) and listener id.
    bound: Option<(f64, String, String)>,
    /// Last time this Mac attached its address to a POST: how many interfaces.
    hint: Option<(f64, f64)>,
    /// Last request the phone actually made to us (THE detection signal), and its op. A hold's loopback
    /// `answer-poll` is this computer asking itself, never the phone, so it does not count.
    served: Option<(f64, Option<String>)>,
    /// Last refusal, so a wrong key does not look like silence.
    reject: Option<(f64, Option<String>)>,
    /// Last bind failure.
    bind_failed: Option<(f64, Option<String>)>,
}

/// JavaScript's `String(value)` for a JSON value (the trace's `lid`).
fn js_string(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_text(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|i| {
                if i.is_null() {
                    String::new()
                } else {
                    js_string(i)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// `parseLanTrace`: fold the trace (newest line last). Unparseable lines are skipped: the file is
/// append-only from several processes and truncated mid-stream, so a torn first line is normal.
fn parse_lan_trace(raw: &str) -> LanTrace {
    use serde_json::Value;
    let mut out = LanTrace::default();
    for line in raw.split('\n') {
        if line.is_empty() || !line.contains("\"lan\"") {
            continue;
        }
        let Some(e) = parse_object(line) else {
            continue;
        };
        if e.get("event").and_then(Value::as_str) != Some("lan") {
            continue;
        }
        let Some(ts) = e.get("ts").and_then(Value::as_f64) else {
            continue;
        };
        let text = |k: &str| e.get(k).and_then(Value::as_str).map(str::to_owned);
        match e.get("result").and_then(Value::as_str) {
            Some("bound") => {
                if let Some(port) = e.get("port").and_then(Value::as_f64) {
                    let lid = match e.get("lid") {
                        None | Some(Value::Null) => String::new(),
                        Some(v) => js_string(v),
                    };
                    out.bound = Some((ts, js_number_text(port), lid));
                }
            }
            Some("hint") => {
                out.hint = Some((ts, e.get("hosts").and_then(Value::as_f64).unwrap_or(0.0)));
            }
            Some("ok") if text("op").as_deref() != Some("answer-poll") => {
                out.served = Some((ts, text("op")));
            }
            Some("reject") => out.reject = Some((ts, text("why"))),
            Some("bind-failed") => {
                let why = text("why");
                // Windows, not the installed engine: no socket this start, whatever an earlier one bound.
                if why.as_deref() == Some(crate::lan::listener::LAN_NOT_INSTALLED) {
                    out.bound = None;
                }
                out.bind_failed = Some((ts, why));
            }
            _ => {}
        }
    }
    out
}

/// A truthy optional string (`x ? … : ""`).
fn truthy(s: Option<&String>) -> Option<&str> {
    s.map(String::as_str).filter(|t| !t.is_empty())
}

/// What the LAN rows call this machine: TypeScript's "this Mac" (Linux included, as 2.5.3 printed it), "this
/// computer" on Windows.
const THIS_MACHINE: &str = if cfg!(windows) {
    "this computer"
} else {
    "this Mac"
};

/// Advertised, never reached. On Windows the likely cause is the firewall: Nomo's socket is allowed only if the
/// user chose Allow access for private networks, and this computer cannot read its own firewall rules without
/// admin rights, so it says what it knows (the phone uses the cloud) and what to check, never "blocked" as a
/// fact (the phone's Local network switch, off by default, looks the same from here).
const NEVER_REACHED: &[&str] = if cfg!(windows) {
    &[
        "phone has not reached this computer directly yet — it uses the cloud",
        "if Local network is on in the app and both are on the same Wi-Fi, Windows Firewall is probably blocking Nomo engine (nomo.exe): allow it on Private networks",
    ]
} else {
    &["phone has NEVER reached this Mac — LAN has not worked yet on this machine"]
};

/// A Windows helper that is not the installed engine never opens the LAN socket (`lan::listener::refuse_bind`).
const NOT_INSTALLED: &str = "not listening — a direct connection needs the Nomo app installed and up to date; your phone uses the cloud";

/// `renderLanTrace`: the LAN rows; empty when this machine has no LAN history at all (LAN is opt-in on
/// the phone). `served` is the number this exists for: the phone's own arrival, stamped by us.
fn render_lan_trace(s: &LanTrace, now: f64) -> Vec<String> {
    if s.bound.is_none() && s.hint.is_none() && s.served.is_none() && s.bind_failed.is_none() {
        return Vec::new();
    }
    if s.bound.is_none()
        && let Some((_, Some(why))) = &s.bind_failed
        && why == crate::lan::listener::LAN_NOT_INSTALLED
    {
        // Nothing listens, so nothing was advertised or reached: one line that says why.
        return vec![NOT_INSTALLED.to_owned()];
    }
    let mut lines = Vec::new();
    if let Some((ts, port, lid)) = &s.bound {
        lines.push(format!(
            "listening on port {port} (id {}) since {}",
            utf16_prefix(lid, 8),
            human_age(now - ts)
        ));
    } else if let Some((ts, why)) = &s.bind_failed {
        let why = truthy(why.as_ref()).map_or(String::new(), |w| format!(" ({w})"));
        lines.push(format!(
            "NOT listening — bind failed {}{why}",
            human_age(now - ts)
        ));
    } else {
        lines.push("not listening".to_owned());
    }
    if let Some((ts, op)) = &s.served {
        let op = truthy(op.as_ref()).map_or(String::new(), |o| format!(" ({o})"));
        lines.push(format!(
            "phone last reached {THIS_MACHINE} {}{op}",
            human_age(now - ts)
        ));
    } else if s.hint.is_some() {
        lines.extend(NEVER_REACHED.iter().map(|l| (*l).to_owned()));
    }
    if let Some((ts, hosts)) = s.hint {
        let plural = if hosts.total_cmp(&1.0).is_eq() {
            ""
        } else {
            "s"
        };
        lines.push(format!(
            "address last advertised {} ({} interface{plural})",
            human_age(now - ts),
            js_number_text(hosts)
        ));
    } else {
        lines.push(
            "address NEVER advertised — it rides on watchdog POSTs, so this needs an active session"
                .to_owned(),
        );
    }
    if let Some((ts, why)) = &s.reject
        && s.served.as_ref().is_none_or(|(served, _)| ts > served)
    {
        let why = truthy(why.as_ref()).map_or(String::new(), |w| format!(": {w}"));
        lines.push(format!("last request REFUSED {}{why}", human_age(now - ts)));
    }
    lines
}

/// The `Cloud push` row (NOM-294): the command socket's state, from its last `cmd-socket` trace line; `None`
/// with no socket history (an older helper, or `NOMO_NO_SERVICES=cmdsocket`).
fn render_cmd_socket(raw: &str, now: f64) -> Option<String> {
    use serde_json::Value;
    // Newest first: only the last parseable socket line matters (a torn line is skipped, as the LAN's).
    let (ts, line) = raw.rsplit('\n').find_map(|l| {
        if !l.contains("\"cmd-socket\"") {
            return None;
        }
        let e = parse_object(l)?;
        if e.get("event").and_then(Value::as_str) != Some("cmd-socket") {
            return None;
        }
        Some((e.get("ts").and_then(Value::as_f64)?, e))
    })?;
    let num = |k: &str| line.get(k).and_then(Value::as_f64);
    let text = |k: &str| line.get(k).and_then(Value::as_str);
    let age = human_age(now - ts);
    let detail = match (num("status"), num("code"), text("why")) {
        (Some(status), ..) => format!(" (HTTP {})", js_number_text(status)),
        (None, Some(code), _) => format!(" (code {})", js_number_text(code)),
        (None, None, Some(why)) => format!(" ({why})"),
        (None, None, None) => String::new(),
    };
    Some(match text("result")? {
        "open" => format!("open since {age} — phone commands arrive at once"),
        "refused" => format!(
            "refused {age}{detail} — not retried until re-paired; commands ride the check-ins"
        ),
        "backoff" => format!(
            "reconnecting{detail}, next try {} s after {age}; commands ride the check-ins",
            whole(num("ms").unwrap_or(0.0) / 1000.0)
        ),
        "closed" => format!("closed {age}{detail}"),
        _ => return None,
    })
}

/// The `Usage` row (NOM-307): what the usage collector last read, how, and when it last reached the phone,
/// from `usage-state.json`. One line per provider, then the upload.
fn usage_rows(state: &crate::usage::UsageState, opted_out: bool, now: f64) -> Vec<String> {
    use crate::usage::{Provider, ReadState, Why, error_backoff_ms};
    if opted_out {
        return vec!["off (no-usage file) — usage limits are not read or sent".to_owned()];
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch ms are far inside f64's exact range"
    )]
    let age = |ms: i64| human_age(now - ms as f64);
    let mut lines = Vec::new();
    for p in Provider::ALL {
        let st = state.provider(p);
        let (name, tool, (major, minor, patch)) = match p {
            Provider::Antigravity => {
                let v = crate::usage::antigravity::MIN_VERSION;
                ("Antigravity", "agy", (v.0, v.1, v.2))
            }
            Provider::Muse => {
                let v = crate::usage::muse::MIN_VERSION;
                ("Muse Code", "muse", (v.0, v.1, v.2))
            }
        };
        let (Some(checked), Some(read)) = (st.checked, st.state) else {
            lines.push(format!(
                "{name}: not read yet (the watchdog runs `{tool} usage` while it is up)"
            ));
            continue;
        };
        let ver = st.ver.as_deref().unwrap_or("?");
        lines.push(match read {
            ReadState::Ok => format!("{name}: read {} with {tool} {ver}", age(checked)),
            ReadState::NotInstalled => format!("{name}: {tool} not found (checked {})", age(checked)),
            ReadState::TooOld => format!(
                "{name}: needs {tool} {major}.{minor}.{patch} or newer (found {ver}) — update {tool}"
            ),
            ReadState::SignedOut => format!(
                "{name}: {tool} is not signed in (checked {}) — run {tool} once to sign in",
                age(checked)
            ),
            // Meta sends none until muse is used in a new 5-hour window: nothing failed.
            ReadState::Error if p == Provider::Muse && st.why == Some(Why::NoData) => format!(
                "{name}: no limits from Meta yet (asked {}) — they come after your next message in {tool}",
                age(checked)
            ),
            ReadState::Error => {
                let why = st
                    .why
                    .and_then(|w| crate::base::json::to_js_json(&w).ok())
                    .unwrap_or_default();
                let kept = st.at.map_or(String::new(), |at| {
                    format!("; last good reading {}", age(at))
                });
                format!(
                    "{name}: last read failed {} ({}), retrying within {} min{kept}",
                    age(checked),
                    why.trim_matches('"'),
                    error_backoff_ms(st) / 60_000
                )
            }
        });
    }
    let u = &state.upload;
    let sent = match (u.at, u.tried) {
        (_, Some(tried)) if u.at != Some(tried) => {
            let answer = u
                .status
                .map_or_else(|| "no answer".to_owned(), |s| format!("HTTP {s}"));
            let last =
                u.at.map_or(String::new(), |at| format!(", last sent {}", age(at)));
            format!(
                "last send to your phone failed {} ({answer}){last}",
                age(tried)
            )
        }
        (Some(at), _) => format!("sent to your phone {}", age(at)),
        (None, _) => "not sent to your phone yet".to_owned(),
    };
    if Provider::ALL
        .iter()
        .any(|p| state.provider(*p).checked.is_some())
        || u.tried.is_some()
    {
        lines.push(sent);
    }
    lines
}

/// What `--plain` says (`plainStatusLines`'s input).
#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "`plainStatusLines`' own input record: independent yes/no facts"
)]
struct Plain<'a> {
    paired: bool,
    pending: bool,
    machine: Option<&'a str>,
    approvals_on: bool,
    last_activity_ago: Option<f64>,
    agent_set_up: bool,
    agent_problem: bool,
}

/// Antigravity's beginner status: one state line, then one line per problem, each with its one fix. No
/// jargon, no paths.
fn plain_status_lines(s: &Plain<'_>) -> Vec<String> {
    let mut lines = Vec::new();
    if s.paired {
        let who = s.machine.map_or(String::new(), |m| format!(" as “{m}”"));
        let last = s
            .last_activity_ago
            .map_or_else(|| "none yet".to_owned(), plain_age);
        let approvals = if s.approvals_on { "on" } else { "paused" };
        lines.push(format!(
            "✅ Connected to your phone{who} · Phone approvals: {approvals} · Last activity: {last}"
        ));
    } else {
        lines.push(if s.pending {
            "⏳ Pairing was started, but your phone hasn't scanned the code yet. Type /nomo-pair to try again.".to_owned()
        } else {
            "❌ This computer isn't connected to your phone yet. Type /nomo-pair to connect it."
                .to_owned()
        });
    }
    if !s.agent_set_up {
        lines.push("⚠️ Antigravity isn't set up to send sessions to Nomo yet. Run the Nomo installer (bunx nomo-ai --antigravity), then restart Antigravity.".to_owned());
    } else if s.agent_problem {
        lines.push("⚠️ Nomo hasn't heard from Antigravity lately. Restart Antigravity — if that doesn't help, run the Nomo installer again (bunx nomo-ai --antigravity).".to_owned());
    }
    if s.paired && !s.approvals_on {
        lines.push(
            "⏸️ Phone approvals are paused. Type /nomo-approvals on to turn them back on."
                .to_owned(),
        );
    }
    lines
}

/// `parseAudience`: the first argument naming an agent; anything else (or nothing) reads as "no agent
/// asked", the everything-in-full render.
fn parse_audience(args: &[String]) -> Option<Agent> {
    args.iter().find_map(|a| Agent::parse(a))
}

// ── file facts ───────────────────────────────────────────────────────────────────────────────────

/// `readMsMarker`: an epoch-ms marker file, or 0 when absent, unreadable, blank or not positive.
fn read_ms_marker(path: &Path) -> f64 {
    fsx::read_state_prefix(path, MARKER_READ_LIMIT)
        .ok()
        .and_then(|t| js_parse_int(js_trim(&t)))
        .filter(|ts| ts.is_finite() && *ts > 0.0)
        .unwrap_or(0.0)
}

/// An agent-owned file's text, or `""` when absent, unreadable or oversized.
fn read_agent_file(path: &Path) -> String {
    fsx::read_limited_following(path, AGENT_FILE_READ_LIMIT).unwrap_or_default()
}

/// `newestFileMtime`: the newest mtime (epoch ms) of a transcript anywhere under `dir`, 0 when none.
/// Like `readdir({withFileTypes})`, a link is never descended into; a matching link is stat'ed through.
fn newest_file_mtime(dir: &Path, transcripts: Transcripts) -> f64 {
    if transcripts == Transcripts::None {
        return 0.0; // matches nothing: the walk could only ever answer 0
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0.0;
    };
    let mut newest = 0.0_f64;
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let m = if kind.is_dir() {
            newest_file_mtime(&entry.path(), transcripts)
        } else if entry
            .file_name()
            .to_str()
            .is_some_and(|n| transcripts.matches(n))
        {
            std::fs::metadata(entry.path())
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
        } else {
            0.0
        };
        newest = newest.max(m);
    }
    newest
}

/// `codexAppServerSocketAvailable`: the M7 bounded connect to the shared control socket.
fn codex_app_server_available(socket: &Path) -> bool {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .is_ok_and(|rt| rt.block_on(crate::codex_bridge::supervisor::socket_accepts(socket)))
}

/// `${process.env.HOME}` as TypeScript interpolated it (an unset HOME reads `undefined`).
fn home(env: &impl EnvLookup) -> String {
    env("HOME").unwrap_or_else(|| "undefined".to_owned())
}

// ── the readout ──────────────────────────────────────────────────────────────────────────────────

/// What the readout reads besides the files: the environment, the clock and the socket probe.
struct Inputs<'a, E: EnvLookup> {
    paths: &'a StatePaths,
    env: &'a E,
    now: f64,
    /// `NOMO_OUTBOX=0`.
    outbox_env_off: bool,
    /// The Codex control-socket probe (asked only when Codex's own section renders).
    codex_socket: &'a dyn Fn() -> bool,
}

/// The entry: argv after the entry name. Always exits 0.
pub fn main(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--check") {
        print(USAGE);
        return 0;
    }
    let paths = StatePaths::from_env(&process_env);
    let seams = Seams::from_env(&process_env);
    let socket = PathBuf::from(codex_app_server_socket(&process_env));
    let probe = || codex_app_server_available(&socket);
    let inputs = Inputs {
        paths: &paths,
        env: &process_env,
        now: ms_f64(seams.clock.now()),
        outbox_env_off: seams.outbox_mode == OutboxMode::Off,
        codex_socket: &probe,
    };
    let plain = args.iter().any(|a| a == "--plain");
    for line in status_lines(&inputs, parse_audience(args), plain) {
        print(&line);
    }
    0
}

#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far inside f64's exact integer range"
)]
fn ms_f64(t: UnixMillis) -> f64 {
    t.0 as f64
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "the clock's own whole milliseconds, back from f64"
)]
fn ms_from(now: f64) -> UnixMillis {
    UnixMillis(now as i64)
}

/// One agent's liveness row and its hooks-not-firing problem (`hooksRow`).
struct HooksRow {
    value: String,
    problem: Option<Problem>,
    stamp: f64,
}

struct HooksQuery<'a> {
    kind: Agent,
    /// It is the agent that asked.
    own: bool,
    /// Its plugin is recorded as installed here.
    installed: bool,
    paired: bool,
    sessions_dir: &'a Path,
    transcripts: Transcripts,
    stamp_path: &'a Path,
    now: f64,
}

/// THE DETECTOR (`hooksAppearStale`) plus its gate: the caller's own agent is always judged (the command
/// only exists as a slash command its plugin ships); somebody else's only on evidence it is set up here
/// (installed, or a liveness stamp at some point), so a plain-Codex user is never warned about Claude.
fn hooks_row(q: &HooksQuery<'_>) -> HooksRow {
    let stamp = read_ms_marker(q.stamp_path);
    if !q.own && !q.installed && stamp <= 0.0 {
        return HooksRow {
            value: "not set up here".to_owned(),
            problem: None,
            stamp,
        };
    }
    // Only meaningful once paired: an unpaired machine's hooks are inert by design.
    let session_mtime = if q.paired {
        newest_file_mtime(q.sessions_dir, q.transcripts)
    } else {
        0.0
    };
    if hooks_appear_stale(q.now, session_mtime, stamp) {
        let seen = if stamp > 0.0 {
            format!("the last one was {}", human_age(q.now - stamp))
        } else {
            "none has ever run".to_owned()
        };
        return HooksRow {
            value: "NOT FIRING".to_owned(),
            problem: Some(Problem {
                what: format!(
                    "{} was active {} but Nomo never heard about it ({seen}) — nothing new will reach your phone.",
                    ui(q.kind).name,
                    human_age(q.now - session_mtime)
                ),
                fix: Some(not_firing_hint(q.kind).to_owned()),
            }),
            stamp,
        };
    }
    let value = if stamp > 0.0 {
        format!("firing · last {}", human_age(q.now - stamp))
    } else if q.own {
        "no activity yet — it stamps on your next turn".to_owned()
    } else if q.installed {
        "set up · nothing heard yet".to_owned()
    } else {
        "not set up here".to_owned()
    };
    HooksRow {
        value,
        problem: None,
        stamp,
    }
}

/// An agent's place in [`Agent::ALL`], the fixed render order.
fn slot(agent: Agent) -> usize {
    Agent::ALL.iter().position(|a| *a == agent).unwrap_or(0)
}

/// Session records by the agent that wrote them, and the total. No `agent` key means Claude; so does a
/// record that does not read or parse as an object (TypeScript's catch kept its `"claude"` default). A
/// literal this build does not know counts in the total and for nobody.
#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "TypeScript's `endsWith(\".json\")` is case-sensitive"
)]
fn count_sessions(paths: &StatePaths) -> ([usize; 7], usize) {
    let mut per_agent = [0_usize; 7];
    let mut total = 0_usize;
    let Ok(entries) = std::fs::read_dir(paths.sessions_dir()) else {
        return (per_agent, total);
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.ends_with(".json"))
        {
            continue;
        }
        total += 1;
        let text = fsx::read_limited(&entry.path(), RECORD_READ_LIMIT).unwrap_or_default();
        let record = parse_object(&text);
        let agent = record
            .as_ref()
            .and_then(|o| o.get("agent"))
            .and_then(serde_json::Value::as_str)
            .filter(|a| !a.is_empty());
        let kind = match agent {
            None => Some(Agent::Claude),
            Some(literal) => Agent::parse(literal),
        };
        if let Some(n) = kind.and_then(|k| per_agent.get_mut(slot(k))) {
            *n += 1;
        }
    }
    (per_agent, total)
}

/// `statusCmd`: every line the command prints, in order.
#[expect(
    clippy::too_many_lines,
    reason = "one linear readout, kept in TypeScript's order so the two read side by side"
)]
fn status_lines<E: EnvLookup>(
    i: &Inputs<'_, E>,
    audience: Option<Agent>,
    plain: bool,
) -> Vec<String> {
    let (paths, env, now) = (i.paths, i.env, i.now);
    let mut out: Vec<String> = Vec::new();

    let devin_config_text =
        read_agent_file(Path::new(&format!("{}/config.json", devin_config_dir(env))));
    // The same two facts the Devin bundle's stand-down reads, so this row cannot disagree with it.
    let devin_via_hooks = crate::agents::devin::hook::installer_active(&devin_config_text, &|p| {
        Path::new(p).exists()
    });
    let devin_via_plugin =
        crate::agents::devin::hook::plugin_installed(&read_agent_file(Path::new(&format!(
            "{}/.local/share/devin/cli/plugins/lock.json",
            home(env)
        ))));
    // The commands to name in a fix. With no calling agent the render falls back to Claude's.
    let reader_ui = if audience == Some(Agent::Devin) && devin_via_plugin && !devin_via_hooks {
        DEVIN_PLUGIN_UI
    } else {
        ui(audience.unwrap_or(Agent::Claude))
    };
    // A fix that always works: the terminal form needs no agent.
    let pair_cmd = terminal_command(paths, "pair");
    let pair_hint = if audience.is_some() {
        format!("{}, or {pair_cmd} in a terminal", reader_ui.pair)
    } else {
        format!("{pair_cmd}, or your agent's pair command")
    };

    // ── header: the build, because every bug report starts with "which version?" ──
    let version = crate::base::version::PLUGIN_VERSION;
    out.push(match audience {
        Some(a) => format!("Nomo {version} · {}", ui(a).name),
        None => format!("Nomo {version}"),
    });

    // ── this computer: true whoever asked ──
    let config = config::load_config(paths);
    let pending = config.is_none() && config::load_pending_config(paths).is_some();
    let paired = config.is_some();
    out.push(String::new());
    if let Some(c) = &config {
        out.push(row(
            "Phone",
            &format!(
                "paired · {} · pairing {}…",
                c.url,
                utf16_prefix(c.pairing_id.as_str(), 8)
            ),
        ));
        // The plan as the server last said it, never a guess: a fresh free-mode marker = Free; no marker
        // and a last-send (written only on a 2xx from the Pro-only route) = Pro; anything else: no row.
        if tier::is_free_mode(paths, ms_from(now)) {
            out.push(row(
                "Plan",
                "Nomo Free — your streak, coding time and live status sync.",
            ));
            out.push(cont(
                "Live sessions, the Dynamic Island and approvals come with Nomo Pro.",
            ));
        } else if !tier::lan_blocked_by_free_mode(paths) && fsx::flag_exists(&paths.last_send()) {
            out.push(row("Plan", "Nomo Pro"));
        }
    } else if pending {
        // Mid-pairing: not broken, just unfinished.
        out.push(row(
            "Phone",
            "waiting for the QR scan — pairing was started but no phone has claimed it",
        ));
        out.push(cont(&format!("→ run {pair_hint} to finish or retry")));
    } else {
        out.push(row(
            "Phone",
            "NOT PAIRED — nothing from this computer reaches the app",
        ));
        // D16: a linked (or special) config.json is never read, whatever it holds. Say why, in plain
        // words, instead of a "run pair" that would not help.
        match fsx::state_file_problem(&paths.config()) {
            Some(problem) => out.push(cont(&super::refused_file_line(
                paths.root(),
                "config.json",
                problem,
                "run status again",
            ))),
            None => out.push(cont(&format!("→ run {pair_hint}"))),
        }
    }

    // D98: the folder was open to other users until a start tightened it. Said plainly, in the D16 words.
    if let Ok(open) = fsx::read_limited(&paths.folder_was_open(), 1024)
        && !open.trim().is_empty()
    {
        let modes: Vec<&str> = open.lines().filter(|l| !l.is_empty()).collect();
        out.push(row(
            "Folder",
            &format!(
                "was open to other users ({}); Nomo has made it private (0700).",
                modes.join(", ")
            ),
        ));
        out.push(cont(
            "For your security, pair this computer again: a file another user put there while it was open could still be theirs.",
        ));
        out.push(cont(&format!("→ run {pair_hint}")));
    }

    if let Some(floor) = hook_runtime().and_then(|(name, v)| runtime_floor_warning(name, &v)) {
        out.push(row("Runtime", &floor.what));
        if let Some(fix) = &floor.fix {
            out.push(cont(&format!("→ {fix}")));
        }
    }

    out.push(row("Engine", &engine_row()));
    if let Some(desktop) = desktop_row(paths) {
        out.push(row("Desktop", &desktop));
    }
    // Where Nomo Desktop is installed (Windows, and the Mac app since NOM-341 slice 8): its own signed updates (NOM-368).
    if let Some((updates, problem)) = crate::desktop::self_update::status(paths, env) {
        out.push(row("Updates", &updates));
        if let Some(problem) = problem {
            out.push(cont(&format!("! {problem}")));
        }
    }

    if paired {
        push_paired_rows(i, audience, reader_ui, &mut out);
    }

    // ── per-agent gathering ──
    let (per_agent, total_sessions) = count_sessions(paths);
    let count = |a: Agent| per_agent.get(slot(a)).copied().unwrap_or(0);
    let session_text = |n: usize| {
        if n == 0 {
            "none yet".to_owned()
        } else if n == total_sessions {
            format!("{n} tracked")
        } else {
            format!("{n} of {total_sessions} tracked here")
        }
    };

    // Native Codex plugin (config.toml) vs the legacy hooks.json path; both at once double-fire (D7.1).
    let codex_home = codex_home(env);
    let plugin = fsx::read_limited_following(
        Path::new(&format!("{codex_home}/config.toml")),
        AGENT_FILE_READ_LIMIT,
    )
    .map_or(NO_CODEX_PLUGIN, |t| parse_codex_plugin_state(&t));
    let legacy_events = fsx::read_limited_following(
        Path::new(&format!("{codex_home}/hooks.json")),
        AGENT_FILE_READ_LIMIT,
    )
    .map_or(0, |t| count_codex_hook_events(&t));

    let hooks = |kind: Agent, installed: bool, dir: &str, transcripts: Transcripts| {
        hooks_row(&HooksQuery {
            kind,
            own: audience == Some(kind),
            installed,
            paired,
            sessions_dir: Path::new(dir),
            transcripts,
            stamp_path: &paths.last_hook(kind),
            now,
        })
    };
    let report = |kind: Agent, row: HooksRow, present: bool| AgentReport {
        kind,
        present: present || count(kind) > 0 || row.stamp > 0.0,
        hooks_label: "Hooks",
        hooks: row.value,
        sessions: session_text(count(kind)),
        session_count: count(kind),
        detail: Vec::new(),
        problems: row.problem.into_iter().collect(),
    };

    // Claude Code: no install signal of its own; treated as installed when it is the caller.
    let claude = report(
        Agent::Claude,
        hooks(
            Agent::Claude,
            audience == Some(Agent::Claude),
            &format!("{}/.claude/projects", home(env)),
            Transcripts::Jsonl,
        ),
        false,
    );

    // Codex: the only agent with a real installed/trusted signal on disk, and the only one carrying
    // misconfigurations another agent's user can (and should) go fix.
    let mut codex = report(
        Agent::Codex,
        hooks(
            Agent::Codex,
            plugin.installed,
            &format!("{codex_home}/sessions"),
            Transcripts::Rollout,
        ),
        plugin.installed || legacy_events > 0,
    );
    // The real verdict, the way Codex itself decides (NOM-290). Hashes the plugin folder: a command may.
    let trust = if plugin.installed && plugin.enabled {
        trust::check(Path::new(&codex_home))
    } else {
        CodexHooks::Unknown
    };
    codex_details(&mut codex, plugin, legacy_events, trust);
    // Capability, not fault: only Codex's own full section shows it, so the socket is probed only then.
    if !plain && matches!(audience, None | Some(Agent::Codex)) {
        codex.detail.push((
            "Plan",
            if cfg!(windows) {
                // No Codex bridge on Windows yet (helper/services.rs): no daemon to start, nothing is down.
                "questions can only be answered here (answering them from your phone is not on Windows yet)"
                    .to_owned()
            } else if (i.codex_socket)() {
                "questions are answerable from your phone".to_owned()
            } else {
                // Not "socket missing": the socket FILE can outlive its daemon; nothing is listening.
                "questions can only be answered here — run `codex app-server daemon start` before launching Codex".to_owned()
            },
        ));
    }

    let opencode = opencode_report(i, audience, count(Agent::OpenCode), &session_text);

    // Cursor: installed = our command in Cursor's user-level hooks.json.
    let cursor_home = cursor_home(env);
    let cursor_hooks_text = read_agent_file(Path::new(&format!("{cursor_home}/hooks.json")));
    let cursor_installed = cursor_hooks_text.contains(CURSOR_HOOK_MARKER);
    let mut cursor = report(
        Agent::Cursor,
        hooks(
            Agent::Cursor,
            cursor_installed,
            &format!("{cursor_home}/projects"),
            Transcripts::Jsonl,
        ),
        cursor_installed,
    );
    // The opt-in phone gate (NOM-289) states its requirement wherever it shows: Cursor ignores a hook's
    // allow, so outside Run Everything a phone Allow is followed by Cursor's own prompt.
    let mode = if installer_lines::cursor_approvals_on(&cursor_hooks_text) {
        "phone approvals on — shell commands wait for your phone; needs Cursor's Run Everything mode"
    } else {
        "read-only — sessions show on your phone; approvals stay in Cursor"
    };
    cursor.detail.push(("Mode", mode.to_owned()));
    // Cursor's Questions panel fires no hook; the helper reads Cursor's own database for it (NOM-292).
    if cursor_installed {
        use crate::agents::cursor_question::{Unavailable, cursor_version, probe};
        // The drift detector runs over the Cursor sessions Nomo tracks (none: the schema check alone).
        let live: Vec<_> = std::fs::read_dir(paths.sessions_dir())
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter_map(|name| crate::session::SessionId::parse(name.strip_suffix(".json")?))
            .filter(|id| {
                crate::session::record::Record::read(&paths.sessions_dir(), id)
                    .is_some_and(|r| r.agent_literal() == Some("cursor"))
            })
            .collect();
        let questions = match probe(&crate::activity::sqlite::cursor_state_db(env), &live) {
            Ok(()) => {
                "watching — your phone shows a hand while Cursor asks; answer on your computer"
                    .to_owned()
            }
            Err(Unavailable::Missing) => "unavailable (Cursor's app data not found)".to_owned(),
            Err(Unavailable::Unreadable) => "unavailable (can't read Cursor's storage)".to_owned(),
            Err(Unavailable::Drift(_)) => format!(
                "Cursor changed how it stores questions (Cursor {}) — the yellow hand is off until Nomo updates",
                cursor_version(env).as_deref().unwrap_or("unknown version")
            ),
        };
        cursor.detail.push(("Questions", questions));
    }
    cursor.problems.extend(duplicate_hooks_problem(
        Installer::Cursor,
        &cursor_hooks_text,
    ));

    // Antigravity, Cursor's twin: installed = our wrapper named in ~/.gemini/config/hooks.json.
    let antigravity_installed = read_agent_file(Path::new(&format!(
        "{}/hooks.json",
        antigravity_config_dir(env)
    )))
    .contains(ANTIGRAVITY_HOOK_MARKER);
    let antigravity_hooks = hooks(
        Agent::Antigravity,
        antigravity_installed,
        "",
        Transcripts::None,
    );
    let (antigravity_stamp, antigravity_problem) =
        (antigravity_hooks.stamp, antigravity_hooks.problem.is_some());
    let mut antigravity = report(Agent::Antigravity, antigravity_hooks, antigravity_installed);
    antigravity.detail.push((
        "Mode",
        "sessions show on your phone; Allow/Deny for shell commands and file writes, and Interrupt"
            .to_owned(),
    ));

    // Devin: our status hook in ~/.config/devin/config.json, or the native plugin in Devin's lock.json.
    // Both → the plugin stands down.
    let devin_hook_named = devin_config_text.contains(DEVIN_HOOK_MARKER);
    let devin_installed = devin_hook_named || devin_via_plugin;
    let mut devin = report(
        Agent::Devin,
        hooks(Agent::Devin, devin_installed, "", Transcripts::None),
        devin_installed,
    );
    let devin_install = if devin_via_plugin && devin_via_hooks {
        Some("both installed — plugin idle (Nomo uses the nomo-ai hooks)")
    } else if devin_via_plugin {
        Some("plugin")
    } else if devin_hook_named {
        Some("hooks (nomo-ai --devin)")
    } else {
        None
    };
    if let Some(install) = devin_install {
        devin.detail.push(("Install", install.to_owned()));
    }
    devin.detail.push((
        "Mode",
        "sessions show on your phone; answer its prompts and questions, or interrupt it".to_owned(),
    ));
    devin.problems.extend(duplicate_hooks_problem(
        Installer::Devin,
        &devin_config_text,
    ));

    // Muse Code: our status line in its settings.json; its rows wait for an app that can draw them.
    let muse_settings = read_agent_file(Path::new(&format!(
        "{}/settings.json",
        muse_config_dir(env)
    )));
    let muse_installed = muse_settings.contains(MUSE_HOOK_MARKER);
    let mut muse = report(
        Agent::Muse,
        hooks(Agent::Muse, muse_installed, "", Transcripts::None),
        muse_installed,
    );
    let app_ready = config
        .as_ref()
        .is_none_or(|c| app_gate::open(paths, &c.pairing_id, Agent::Muse));
    // A free pairing gets no word from the phone at all, so there is nothing to wait for.
    let free = paired && tier::is_free_mode(paths, ms_from(now));
    muse.detail.push((
        "Mode",
        if free {
            "counts in your coding time; seeing and answering its sessions on your phone needs Nomo Pro"
        } else if app_ready {
            "sessions show on your phone; answer its prompts and questions, message it or interrupt it"
        } else {
            "waiting for the app: open Nomo 2.5.10 or newer on your iPhone while muse is running"
        }
        .to_owned(),
    ));
    muse.problems
        .extend(duplicate_hooks_problem(Installer::Muse, &muse_settings));

    if plain {
        // --plain gathers exactly what the readout gathers, prints none of it, and says it in plain words.
        let last = if antigravity_stamp > 0.0 {
            antigravity_stamp
        } else {
            read_ms_marker(&paths.last_send())
        };
        return plain_status_lines(&Plain {
            paired,
            pending,
            machine: config.as_ref().and_then(|c| c.machine_name.as_deref()),
            approvals_on: tier::local_approvals(paths) == Approvals::On,
            last_activity_ago: (last > 0.0).then_some(now - last),
            agent_set_up: antigravity_installed,
            agent_problem: antigravity_problem,
        });
    }

    // ── render ──
    let reports = [claude, codex, opencode, cursor, antigravity, devin, muse];
    if let Some(a) = audience {
        // The subject, in full and immediately under the machine facts; then everyone else that has left
        // a trace, one line each (problems still in full: proportion, not censorship).
        if let Some(own) = reports.get(slot(a)) {
            render_own(own, &format!("{} — you are here", ui(a).name), &mut out);
        }
        let mut others = reports
            .iter()
            .filter(|r| r.kind != a && r.present)
            .peekable();
        if others.peek().is_some() {
            out.push(String::new());
            out.push("Also on this computer".to_owned());
            let status_cmd = terminal_command(paths, "status");
            for r in others {
                render_other(r, &status_cmd, &mut out);
            }
        }
    } else {
        for r in &reports {
            render_own(r, ui(r.kind).name, &mut out);
        }
    }
    out
}

/// NOM-247: more than one Nomo line on one of the agent's events (2.5.4's installer re-run after 2.5.5's,
/// or a hand edit), so every hook there runs twice. 2.5.5's installer keeps exactly one, so it is the fix;
/// `--ref main` because after a roll-back `~/.nomo` may still be the 2.5.4 checkout, whose installer adds
/// the second line instead of removing it.
fn duplicate_hooks_problem(installer: Installer, config_text: &str) -> Option<Problem> {
    if !installer_lines::duplicated(installer, config_text) {
        return None;
    }
    let (what, fix) = match installer {
        Installer::Cursor => (
            "Nomo's hooks are installed twice in Cursor — every Cursor event is sent twice.",
            "run `bunx nomo-ai --ref main --cursor` (it keeps one), then restart Cursor — docs.nomo.gg/sessions/troubleshooting#hooks-installed-twice",
        ),
        Installer::Devin => (
            "Nomo's hooks are installed twice in Devin — every event is sent twice and each approval shows two cards on your phone.",
            "run `bunx nomo-ai --ref main --devin` (it keeps one), then restart devin — docs.nomo.gg/sessions/troubleshooting#hooks-installed-twice",
        ),
        Installer::Muse => (
            "Nomo's hooks are installed twice in Muse Code — every event is sent twice.",
            "run `bunx nomo-ai --muse` again (it keeps one), then restart muse — docs.nomo.gg/sessions/troubleshooting#hooks-installed-twice",
        ),
    };
    Some(Problem {
        what: what.to_owned(),
        fix: Some(fix.to_owned()),
    })
}

/// Nomo Desktop (NOM-338): whether it runs, and start at login as the companion last saw it (this binary never
/// asks the OS: that would link the OS framework into every hook start). No row on a computer that has never
/// run it, so nothing changes for people who don't use it.
fn desktop_row(paths: &StatePaths) -> Option<String> {
    use crate::desktop::{ids, login_item::Report};
    let running = crate::desktop::running(paths);
    let login = crate::desktop::login_item::report(paths);
    if running.is_none() && login == Report::Unknown {
        return None;
    }
    let settings = if cfg!(windows) {
        "Windows Settings"
    } else {
        "System Settings"
    };
    let mut parts = vec![match running {
        Some(Some(p)) => format!(
            "{} app running (pid {}) — keeps the helper running while paired",
            ids::APP_NAME,
            p.pid.0
        ),
        Some(None) => format!(
            "{} app running — keeps the helper running while paired",
            ids::APP_NAME
        ),
        None => format!(
            "{} app not running — the helper stops when idle",
            ids::APP_NAME
        ),
    }];
    // Windows says "sign-in" (Settings > Apps > Startup), macOS "login".
    let at = if cfg!(windows) { "sign-in" } else { "login" };
    match login {
        Report::On => parts.push(format!("starts at {at}")),
        Report::OptedOut => parts.push(format!("start at {at} off")),
        // macOS only (Windows never asks): where to allow it.
        Report::NeedsApproval => parts.push(format!(
            "start at {at} waits for your approval in {settings}, under General > Login Items"
        )),
        // Windows: Nomo Desktop lists a gone item again switched off (`login_item::Action::RestoreOff`); when it
        // could not, `reset` adds it back (`login_item::forget_turned_off`).
        Report::TurnedOffInOs if cfg!(windows) => parts.push(format!(
            "start at {at} turned off — switch it on in Task Manager > Startup apps (Startup on Windows 10), or run {} if Nomo is not listed",
            terminal_command(paths, "reset")
        )),
        Report::TurnedOffInOs => parts.push(format!("start at {at} turned off in {settings}")),
        Report::Unknown => {}
    }
    Some(parts.join(" · "))
}

/// The Delivery row's helper half on Windows when it is not running: Nomo Desktop keeps it running there.
const HELPER_IDLE_ON_WINDOWS: &str = "helper not running — the Nomo app starts it at sign-in";

/// The paired-only machine rows: Delivery, Outbox, LAN, Approvals.
fn push_paired_rows<E: EnvLookup>(
    i: &Inputs<'_, E>,
    audience: Option<Agent>,
    reader_ui: Ui,
    out: &mut Vec<String>,
) {
    let (paths, now) = (i.paths, i.now);
    // The watchdog is spawned BY the hooks, so "not running" on an idle machine is normal: say so. Windows:
    // Nomo Desktop starts the helper at sign-in and keeps it running, so that is the line there.
    let watchdog = fsx::read_state_prefix(&paths.watchdog_pid(), MARKER_READ_LIMIT)
        .ok()
        .and_then(|t| js_parse_int(js_trim(&t)))
        .filter(|p| *p > 0.0)
        .and_then(Pid::from_f64)
        .filter(|p| procs::alive(*p))
        .map_or_else(
            || {
                if cfg!(windows) {
                    HELPER_IDLE_ON_WINDOWS.to_owned()
                } else {
                    "watchdog idle (the next turn starts it)".to_owned()
                }
            },
            |p| {
                let name = if cfg!(windows) { "helper" } else { "watchdog" };
                format!("{name} running (pid {})", p.0)
            },
        );
    let sent = read_ms_marker(&paths.last_send());
    let last_send = if sent > 0.0 {
        format!("last event sent {}", human_age(now - sent))
    } else {
        "nothing sent yet".to_owned()
    };
    out.push(row("Delivery", &format!("{last_send} · {watchdog}")));

    // The hook outbox, off only by NOMO_OUTBOX=0 or the `no-outbox` kill switch. Frames waiting with no
    // watchdog running are delivered by the next one.
    if i.outbox_env_off {
        out.push(row("Outbox", "off (NOMO_OUTBOX=0) — hooks upload directly"));
    } else if tier::outbox_killed(paths) {
        out.push(row(
            "Outbox",
            "off (no-outbox file) — hooks upload directly",
        ));
    } else {
        let mut waiting = 0_usize;
        let mut oldest: Option<i64> = None;
        if let Ok(entries) = std::fs::read_dir(paths.outbox_dir()) {
            for entry in entries.flatten() {
                if let Some(parsed) = entry.file_name().to_str().and_then(parse_outbox_name) {
                    waiting += 1;
                    oldest = Some(oldest.map_or(parsed.written_at, |o| o.min(parsed.written_at)));
                }
            }
        }
        let oldest = oldest.map_or(String::new(), |o| {
            format!(
                ", oldest {} s",
                whole((now - ms_f64(UnixMillis(o))) / 1000.0)
            )
        });
        out.push(row("Outbox", &format!("on, {waiting} waiting{oldest}")));
    }

    // LAN, from the trace the listener already writes; silent with no LAN history (on Windows the listener
    // binds only once the pairing is keyed, NOM-347).
    let trace = fsx::read_limited(&paths.session_trace(), TRACE_READ_LIMIT).unwrap_or_default();
    let lan = render_lan_trace(&parse_lan_trace(&trace), now);
    if let Some((first, rest)) = lan.split_first() {
        out.push(row("LAN", first));
        out.extend(rest.iter().map(|l| cont(l)));
    }
    if let Some(socket) = render_cmd_socket(&trace, now) {
        out.push(row("Cloud push", &socket));
    }
    let usage = crate::usage::UsageState::load(&paths.usage_state());
    let usage = usage_rows(&usage, fsx::flag_exists(&paths.no_usage()), now);
    if let Some((first, rest)) = usage.split_first() {
        out.push(row("Usage", first));
        out.extend(rest.iter().map(|l| cont(l)));
    }

    // The whole answer to "why didn't my phone ask me?". A free pairing never holds, so it outranks the
    // switch ("on" would be false). The same on Windows, where Claude Code and OpenCode hold prompts too.
    if tier::is_free_mode(paths, ms_from(now)) {
        out.push(row(
            "Approvals",
            "off — free pairing, prompts stay in this terminal",
        ));
    } else if tier::local_approvals(paths) == Approvals::On {
        out.push(row(
            "Approvals",
            "on — permission prompts are held and sent to your phone",
        ));
    } else {
        out.push(row(
            "Approvals",
            "PAUSED — prompts stay in this terminal, your phone is never asked",
        ));
        out.push(cont(&if audience.is_some() {
            format!("→ run {}", reader_ui.approvals_on)
        } else {
            format!(
                "→ run your agent's approvals command, e.g. {}",
                reader_ui.approvals_on
            )
        }));
    }
}

/// Codex's Plugin row and its misconfigurations. `trust` is Codex's own verdict on Nomo's hooks; the row
/// never counts trust entries, which stay in `config.toml` long after an update made them stale.
fn codex_details(
    codex: &mut AgentReport,
    plugin: CodexPlugin,
    legacy_events: usize,
    trust: CodexHooks,
) {
    let plugin_state = if plugin.installed {
        if plugin.enabled {
            match trust {
                CodexHooks::Trusted => "installed, hooks trusted",
                CodexHooks::NeedsRetrust => "installed, hooks PAUSED until you re-trust them",
                CodexHooks::Untrusted => "installed, hooks NOT trusted",
                CodexHooks::Unknown => "installed, hook trust unknown",
            }
            .to_owned()
        } else {
            "installed, disabled".to_owned()
        }
    } else if legacy_events > 0 {
        // No native plugin, but the legacy hooks.json path is still wired: functional, not supported.
        format!("legacy hooks.json ({legacy_events} events)")
    } else {
        "not installed".to_owned()
    };
    let mut problem = |what: String, fix: &str| {
        codex.problems.push(Problem {
            what,
            fix: Some(fix.to_owned()),
        });
    };
    if plugin.installed && !plugin.enabled {
        problem(
            "The Nomo plugin is switched off in Codex — Codex sessions never reach your phone."
                .to_owned(),
            "re-enable the nomo plugin in Codex",
        );
    }
    if plugin.installed && plugin.enabled && trust == CodexHooks::Untrusted {
        problem(
            "Codex has not trust-reviewed Nomo's hooks, so Codex sessions stay invisible."
                .to_owned(),
            "in Codex run /hooks and trust the Nomo entries",
        );
    }
    // Codex re-checks a plugin's whole folder before each hook: every Nomo update pauses them all.
    if plugin.installed && plugin.enabled && trust == CodexHooks::NeedsRetrust {
        problem(
            "Codex: Nomo's hooks are paused until you re-trust them in Codex — Codex asks again after every Nomo update, and until then Codex sessions don't reach your phone.".to_owned(),
            "in Codex run /hooks and trust the Nomo entries",
        );
    }
    // Double-fire (D7.1): the native plugin AND the legacy hooks.json both fire every event.
    if plugin.installed && plugin.enabled && legacy_events > 0 {
        problem(
            format!(
                "~/.codex/hooks.json still has {legacy_events} legacy Nomo event(s) — every Codex event is sent twice."
            ),
            "delete the Nomo entries (command contains codex-status.mjs) from ~/.codex/hooks.json",
        );
    }
    // Auto-discovery double-fire: Codex also runs the Claude plugin's hooks once they are trusted there.
    // Not when the Claude plugin is switched off in Codex: its trust entries are then stale, never run.
    if plugin.trusted > 0 && plugin.cc_trusted > 0 && !plugin.cc_disabled {
        problem(
            "Also runs the Claude Code plugin's hooks on every Codex event — double the work, no benefit.".to_owned(),
            "in Codex run /hooks and untrust the `nomo-cc@nomo` entries",
        );
    }
    codex.detail.push(("Plugin", plugin_state));
    if !plugin.installed && legacy_events > 0 {
        codex.detail.push((
            "",
            "these still work, but the native Nomo plugin is the supported path now".to_owned(),
        ));
    }
}

/// OpenCode: no hooks and no transcript directory, so its evidence is the liveness stamp its resident
/// plugin writes and the installed stub (GLOBAL scope only: this command has no project context). The
/// stub names the bundle it re-exports, which is checked: a moved checkout fails silently, forever.
fn opencode_report<E: EnvLookup>(
    i: &Inputs<'_, E>,
    audience: Option<Agent>,
    sessions: usize,
    session_text: &dyn Fn(usize) -> String,
) -> AgentReport {
    let stamp = read_ms_marker(&i.paths.last_hook(Agent::OpenCode));
    // The first readable candidate decides, Nomo stub or not.
    let stub = opencode_stub_paths(i.env)
        .iter()
        .find_map(|p| fsx::read_limited_following(Path::new(p), AGENT_FILE_READ_LIMIT).ok());
    let target = stub.as_deref().and_then(opencode_stub_target);
    let mut problems = Vec::new();
    if let Some(target) = target
        && !fsx::flag_exists(Path::new(&*target))
    {
        problems.push(Problem {
            what: format!(
                "The OpenCode plugin points at {target}, which is gone — OpenCode loads nothing."
            ),
            fix: Some(
                "re-run plugin/scripts/opencode-install.sh from your nomo checkout".to_owned(),
            ),
        });
    }
    // NOT a warning when merely quiet: "installed, never ran" cannot be told from "ran before, now
    // silent" (no transcript mtime to judge against), so the row states the fact.
    let quiet = stamp <= 0.0 && stub.is_some();
    let liveness = if stamp > 0.0 {
        format!("loaded · last activity {}", human_age(i.now - stamp))
    } else if quiet {
        "installed · no activity yet".to_owned()
    } else if audience == Some(Agent::OpenCode) {
        "no activity yet — the plugin stamps on your next turn".to_owned()
    } else {
        "not set up here".to_owned()
    };
    AgentReport {
        kind: Agent::OpenCode,
        present: stub.is_some() || sessions > 0 || stamp > 0.0,
        hooks_label: "Plugin",
        hooks: liveness,
        sessions: session_text(sessions),
        session_count: sessions,
        detail: if quiet {
            vec![(
                "",
                "plugins load once at OpenCode start — restart it if sessions aren't reaching your phone".to_owned(),
            )]
        } else {
            Vec::new()
        },
        problems,
    }
}

/// Every reader a planted or hand-edited file reaches (the session trace, Codex's `hooks.json` and
/// `config.toml`), on one input, for the fuzz target `fuzz_targets/status_inputs.rs`. Returns the lines the
/// LAN readout would print.
pub fn read_planted_text(text: &str, now: f64) -> Vec<String> {
    let _ = count_codex_hook_events(text);
    let _ = parse_codex_plugin_state(text);
    let _ = runtime_floor_warning("bun", text);
    let _ = render_cmd_socket(text, now);
    render_lan_trace(&parse_lan_trace(text), now)
}

#[cfg(test)]
mod tests;
