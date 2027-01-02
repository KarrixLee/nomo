//! Answering an Antigravity tool permission from the phone: which `PreToolUse` calls go to the phone (the
//! user's own `permissions` rules decide first), Nomo's own skill commands, the exact-retry pass, and the
//! translation of the hold's decision line into Antigravity's wire (`core/antigravity-approval.ts`, the
//! template in `plugin/scripts/antigravity-skill-command.mjs`).
//!
//! THE WIRE (verified against agy 1.4.8, 2026-10-27): `{"decision":"auto_approve"}` runs the tool where the
//! default policy would prompt; `{"decision":"deny","reason":"…"}` blocks it; `{"decision":"allow"}` is no
//! opinion (Antigravity's own policy). What a bad answer means changed: up to agy 1.5.24 `{}`, a non-zero
//! exit, garbage or the hook timeout BLOCKED the tool; since 1.5.25 (an empty answer: 1.5.30) the call goes on
//! to agy's own policy. So every path without a phone answer answers [`FALLBACK_LINE`], which means the same
//! on all of them, and the shell wrapper re-validates whatever is printed against exactly these bytes.
//!
//! WHAT GOES TO THE PHONE: the installer's matcher limits the hook to [`CARD_TOOLS`] (shell + file writes),
//! and a call the user's own settings.json `permissions` decide passes untouched: anything a `deny` rule may
//! match (Deny > Ask > Allow: the phone never overrides a local deny), or a plain-prefix `allow` no `ask`
//! rule touches. Workspace writes are NOT exempt (agy 1.4.8 prompted for one in the spike).
//!
//! AUTO MODE: when agy's settings.json saves `"agentMode": "auto"`, agy decides itself and asks on the
//! computer about what it finds risky, so no card is made ([`auto_mode_saved`]). A phone Stop still denies,
//! and a write into Nomo's own folders still goes to the phone. The hook is not told the mode: one chosen
//! with Shift+Tab or `--mode` is invisible, and so is Auto as agy's default when none is saved.
//!
//! "ALWAYS ALLOW" IS NOT OFFERED: `permissionOverrides` persistence is undocumented. A phone that sends
//! `allow_always` anyway gets a plain `auto_approve`.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::hook::{AgyInput, STOP_REASON};
use crate::agents::Agent;
use crate::base::clock::UnixMillis;
use crate::base::config::load_config;
use crate::base::json::{JsonObject, js_number_text, parse_object, to_js_json};
use crate::base::jsstr::{is_js_whitespace, js_to_number, js_trim};
use crate::base::paths::{EnvLookup, node};
use crate::hold::run::{HoldCall, HoldEnv, Stdin, Stop, run_hold, trace_exit_event};
use crate::hook::HookEnv;
use crate::session::SessionId;

/// No phone answer: defer to Antigravity's own policy.
pub const FALLBACK_LINE: &str = r#"{"decision":"allow"}"#;
/// The phone (or Nomo, for its own commands) approved.
pub const AUTO_APPROVE_LINE: &str = r#"{"decision":"auto_approve"}"#;
/// The deny a phone Stop answers with.
pub const STOP_DENY_LINE: &str = r#"{"decision":"deny","reason":"Stopped from phone"}"#;

/// Hook budget, mirroring Claude Code's `PermissionRequest`: each layer strictly inside the next so the hook
/// timeout (which BLOCKS the tool) is never reached: hold deadline (T − 600 s) < the entry's fallback cap
/// (T − 300 s) < the wrapper's kill guard (T − 120 s) < T.
pub const APPROVAL_TIMEOUT_S: u32 = 86_400;
pub const HOLD_DEADLINE_MS: u32 = (APPROVAL_TIMEOUT_S - 600) * 1000;
pub const ENTRY_CAP_MS: u32 = (APPROVAL_TIMEOUT_S - 300) * 1000;

/// The card the phone already draws for a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum CardTool {
    #[serde(rename = "shell")]
    Shell,
    Write,
    Edit,
}

impl CardTool {
    pub const fn as_str(self) -> &'static str {
        match self {
            CardTool::Shell => "shell",
            CardTool::Write => "Write",
            CardTool::Edit => "Edit",
        }
    }
}

/// Antigravity tool → card. CLI names (agy 1.4.8) and the desktop/IDE names from its hooks docs. A closed
/// table: a name such as `constructor` is no tool (TypeScript's `in` looked through the prototype; see the
/// plan 5.6 D22, the same rule as D12).
pub const CARD_TOOLS: [(&str, CardTool); 6] = [
    ("run_command", CardTool::Shell),
    ("write_file", CardTool::Write),
    ("write_to_file", CardTool::Write),
    ("edit_file", CardTool::Edit),
    ("replace_file_content", CardTool::Edit),
    ("multi_replace_file_content", CardTool::Edit),
];

fn card_tool(name: &str) -> Option<CardTool> {
    CARD_TOOLS.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

/// The user's own `permissions.{allow,ask,deny}`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

/// A settings.json is a few KB; anything far larger is not read.
const SETTINGS_READ_LIMIT: usize = 4 * 1024 * 1024;

/// The settings.json of one Antigravity data dir; `None` when absent, unreadable or not an object. Read-only.
fn settings(dir: &str) -> Option<JsonObject> {
    let path = format!("{dir}/settings.json");
    let text =
        crate::base::fsx::read_limited_following(Path::new(&path), SETTINGS_READ_LIMIT).ok()?;
    parse_object(&text)
}

/// The `toolPermission` values under which Auto decides by itself. agy documents one more, `strict`, which it
/// ranks above Auto; a value it adds later may do so too.
const LENIENT_PERMISSIONS: [&str; 3] = ["request-review", "always-proceed", "proceed-in-sandbox"];

/// Does agy's own settings.json say it runs this conversation in Auto mode? Only a plain `"agentMode":
/// "auto"`, for a conversation of the CLI (the desktop app keeps its mode elsewhere), with no
/// `toolPermission` or one of [`LENIENT_PERMISSIONS`]. Anything else, a file that cannot be read and a
/// setting of an unknown shape included, is "no": the card is shown.
pub fn auto_mode_saved(transcript_path: Option<&str>, env: &impl EnvLookup) -> bool {
    let [_, cli] = crate::activity::sqlite::antigravity_data_dirs(env);
    if crate::activity::sqlite::antigravity_data_dir_for(transcript_path, env).as_ref()
        != Some(&cli)
    {
        return false;
    }
    let Some(settings) = settings(&cli) else {
        return false;
    };
    let lenient = match settings.get("toolPermission") {
        None => true,
        Some(Value::String(policy)) => LENIENT_PERMISSIONS.contains(&policy.as_str()),
        Some(_) => false,
    };
    lenient && settings.get("agentMode").and_then(Value::as_str) == Some("auto")
}

/// The rules from the settings.json beside this conversation's data dir (the CLI keeps them in
/// `~/.gemini/antigravity-cli/settings.json`; the desktop app in its UI), or, when the transcript does not
/// say which, the union of both dirs, which is safe: every rule only ever makes us answer "no opinion".
/// Absent or unreadable → no rules from that dir. Read-only.
pub fn load_rules(transcript_path: Option<&str>, env: &impl EnvLookup) -> Rules {
    let mut out = Rules::default();
    let dirs = match crate::activity::sqlite::antigravity_data_dir_for(transcript_path, env) {
        Some(dir) => vec![dir],
        None => crate::activity::sqlite::antigravity_data_dirs(env).to_vec(),
    };
    for dir in dirs {
        let Some(root) = settings(&dir) else {
            continue;
        };
        let Some(permissions) = root.get("permissions").filter(|p| !p.is_null()) else {
            continue;
        };
        let list = |key: &str| -> Vec<String> {
            permissions
                .get(key)
                .and_then(Value::as_array)
                .map_or_default(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
        };
        out.allow.extend(list("allow"));
        out.ask.extend(list("ask"));
        out.deny.extend(list("deny"));
    }
    out
}

/// Words that run a LATER word (or a `-c` string / eval argument) as a command: privilege and process
/// wrappers, shells and eval (their quoted script's words are already in the segment: quotes are dropped),
/// find's -exec, and the compound-command keywords (`then rm`, `! rm`).
const WRAPPERS: [&str; 48] = [
    "sudo",
    "doas",
    "env",
    "command",
    "exec",
    "nice",
    "time",
    "nohup",
    "xargs",
    "builtin",
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "mksh",
    "fish",
    "eval",
    "source",
    ".",
    "timeout",
    "gtimeout",
    "watch",
    "stdbuf",
    "ionice",
    "chrt",
    "taskset",
    "setsid",
    "flock",
    "unbuffer",
    "caffeinate",
    "script",
    "parallel",
    "find",
    "busybox",
    "arch",
    "chroot",
    "runuser",
    "su",
    "nsenter",
    "if",
    "then",
    "else",
    "elif",
    "do",
    "while",
    "until",
    "!",
];

/// `/^[A-Za-z_][A-Za-z0-9_]*=/`: a `VAR=value` assignment word.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// `line.split(/[;&|\n\r(){}]|\$\(/)` with the backtick in the class too: the segments between command
/// separators, substitutions and groupings.
fn segments(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let cut = match c {
            ';' | '&' | '|' | '\n' | '\r' | '`' | '(' | ')' | '{' | '}' => Some(1),
            '$' if chars.peek().is_some_and(|(_, n)| *n == '(') => {
                chars.next();
                Some(2)
            }
            _ => None,
        };
        if let Some(len) = cut {
            out.push(line.get(start..i).unwrap_or(""));
            start = i + len;
        }
    }
    out.push(line.get(start..).unwrap_or(""));
    out
}

/// Every word that may RUN as a command somewhere in `line`, basename'd and unquoted. Deliberately loose (a
/// false hit only makes us say "no opinion"): split on separators, substitutions and groupings; drop quotes
/// and backslashes; skip `VAR=…` assignments; after a wrapper every later non-flag word counts (its own
/// options cannot be told from the command without knowing each wrapper's flags).
pub fn command_words(line: &str) -> Vec<String> {
    let base = |w: &str| w.rsplit('/').next().unwrap_or(w).to_owned();
    let mut out = Vec::new();
    for segment in segments(line) {
        let unquoted: String = segment
            .chars()
            .filter(|c| !matches!(c, '\'' | '"' | '\\'))
            .collect();
        let words: Vec<&str> = js_trim(&unquoted)
            .split(is_js_whitespace)
            .filter(|w| !w.is_empty())
            .collect();
        let Some(i) = words.iter().position(|w| !is_assignment(w)) else {
            continue;
        };
        let Some(first_word) = words.get(i) else {
            continue;
        };
        let first = base(first_word);
        let wraps = WRAPPERS.contains(&first.as_str());
        if !first.is_empty() {
            out.push(first);
        }
        if wraps {
            for w in words.iter().skip(i + 1) {
                if !w.starts_with('-') && !is_assignment(w) {
                    out.push(base(w));
                }
            }
        }
    }
    out
}

/// A `regex:` rule's pattern, JavaScript syntax: compiled, so a valid one matches only what it matches; one
/// that does not compile (or gives up at run time) counts as matching everything (deny/ask side only: the
/// safe reading).
fn regex_matches(pattern: &str, target: &str) -> bool {
    match fancy_regex::Regex::new(pattern) {
        Ok(re) => re.is_match(target).unwrap_or(true),
        Err(_) => true,
    }
}

/// `/^([a-z_]+)\((.*)\)$/s` on the trimmed rule: its action and the text inside the parentheses.
fn parse_rule(rule: &str) -> Option<(&str, &str)> {
    let rule = js_trim(rule);
    let name_end = rule
        .find(|c: char| !(c.is_ascii_lowercase() || c == '_'))
        .unwrap_or(rule.len());
    let name = rule.get(..name_end).filter(|n| !n.is_empty())?;
    let inner = rule.get(name_end..)?.strip_prefix('(')?.strip_suffix(')')?;
    Some((name, inner))
}

/// `s.split(/\s+/)`: runs of JavaScript whitespace separate; a leading or trailing run leaves an empty
/// piece, and `""` splits into `[""]`.
fn js_words(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_run = false;
    for (i, c) in s.char_indices() {
        if is_js_whitespace(c) {
            if !in_run {
                out.push(s.get(start..i).unwrap_or(""));
                in_run = true;
            }
        } else if in_run {
            start = i;
            in_run = false;
        }
    }
    out.push(if in_run {
        ""
    } else {
        s.get(start..).unwrap_or("")
    });
    out
}

/// Does a rule of `action` match `target`?
///  - DENY/ASK side (`exact` false): LOOSE, a hit only ever makes us defer to Antigravity: a command rule
///    matches when its first word is ANY command word of the line (`sudo rm`, `/bin/rm`, `FOO=1 rm`,
///    `ls && rm`, `$(rm …)`).
///  - ALLOW side (`exact` true): STRICT, a plain single command whose words start with the rule's words;
///    anything with separators, subshells, quotes, escapes or line breaks never passes, and a `regex:` allow
///    rule never passes anything (the phone still asks).
fn rule_matches(
    rule: &str,
    action: &str,
    target: &str,
    workspace: Option<&str>,
    exact: bool,
) -> bool {
    let Some((name, inner)) = parse_rule(rule) else {
        return false;
    };
    if name != action {
        return false;
    }
    let want = js_trim(inner);
    if want == "*" {
        return true;
    }
    if let Some(pattern) = want.strip_prefix("regex:") {
        return !exact && regex_matches(pattern, target);
    }
    if action == "command" {
        let want_words = js_words(want);
        if !exact {
            let first = want_words
                .first()
                .map_or("", |w| w.rsplit('/').next().unwrap_or(w));
            return want == js_trim(target) || command_words(target).iter().any(|w| w == first);
        }
        if target.contains([
            ';', '&', '|', '$', '`', '<', '>', '(', ')', '{', '}', '\n', '\r', '\\', '\'', '"',
        ]) {
            return false;
        }
        let have = js_words(js_trim(target));
        return want_words.len() <= have.len() && want_words.iter().zip(&have).all(|(w, h)| w == h);
    }
    let base = if node::is_absolute(want) {
        Cow::Borrowed(want)
    } else if let Some(ws) = workspace {
        Cow::Owned(node::resolve(ws, want))
    } else {
        return false;
    };
    let root = base.trim_end_matches('/');
    target == root
        || target
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The Claude-shaped tool input the phone's card shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum CardInput<'a> {
    Shell {
        command: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<&'a str>,
    },
    File {
        file_path: &'a str,
    },
}

/// One phone request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest<'a> {
    #[serde(serialize_with = "serialize_session")]
    pub session_id: SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<&'a str>,
    /// Antigravity's tool name.
    pub agy_tool: &'a str,
    /// The card name the phone sees.
    pub tool_name: CardTool,
    pub tool_input: CardInput<'a>,
    /// A write into one of the protected dirs: always the phone's to decide.
    #[serde(skip)]
    pub protected: bool,
}

fn serialize_session<S: serde::Serializer>(id: &SessionId, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(id.as_str())
}

impl ApprovalRequest<'_> {
    pub fn command(&self) -> Option<&str> {
        match self.tool_input {
            CardInput::Shell { command, .. } => Some(command),
            CardInput::File { .. } => None,
        }
    }
}

/// The parsed `toolCall` of a `PreToolUse` payload: its `name` and `args` (an object, else empty).
#[derive(Debug, Default)]
pub struct ToolCall {
    pub name: Option<String>,
    pub args: Map<String, Value>,
}

impl ToolCall {
    /// `input.toolCall` read the way TypeScript did (`call?.name`, `typeof call?.args === "object"`; an
    /// array's entries become index keys, as `Object.entries` lists them).
    pub fn of(input: &AgyInput<'_>) -> ToolCall {
        let Some(mut call) = input.tool_call.and_then(|raw| parse_object(raw.get())) else {
            return ToolCall::default();
        };
        let name = call
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .map(str::to_owned);
        let args = match call.shift_remove("args") {
            Some(Value::Object(m)) => m,
            Some(Value::Array(items)) => items
                .into_iter()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v))
                .collect(),
            _ => Map::new(),
        };
        ToolCall { name, args }
    }

    fn arg(&self, key: &str) -> Option<&str> {
        self.args
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }
}

/// How many links to missing targets one path is followed through (a loop has no end).
const MAX_DANGLING_LINKS: usize = 16;

/// The file a write to `path` would really land in: the nearest part that exists, resolved through links, and
/// the missing rest as named. A link whose target is missing is followed too, because the write creates it.
fn real_target(path: &Path) -> PathBuf {
    let mut path = path.to_path_buf();
    for _ in 0..MAX_DANGLING_LINKS {
        let Some((found, real)) = path.ancestors().find_map(|part| {
            std::fs::canonicalize(part)
                .or_else(|_| {
                    let link = std::fs::read_link(part)?;
                    Ok::<_, std::io::Error>(part.parent().unwrap_or(part).join(link))
                })
                .ok()
                .map(|real| (part, real))
        }) else {
            break;
        };
        let rest = path.strip_prefix(found).unwrap_or(Path::new(""));
        let next = real.join(rest);
        if next == path {
            break;
        }
        path = next;
    }
    path
}

/// Is `path` this folder or in it? The file systems of macOS and Windows ignore case.
fn is_in(path: &Path, dir: &Path) -> bool {
    if cfg!(any(target_os = "macos", windows)) {
        let fold = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        fold(path).starts_with(fold(dir))
    } else {
        path.starts_with(dir)
    }
}

/// Would a write to `target` land in one of the `protected` dirs, by its name or through a link?
fn writes_into(target: &str, protected: &[&str]) -> bool {
    let named = PathBuf::from(node::resolve(".", target));
    let real = real_target(&named);
    protected.iter().any(|dir| {
        let dir = PathBuf::from(node::resolve("/", dir));
        is_in(&named, &dir) || is_in(&real, &real_target(&dir))
    })
}

/// The phone request for one `PreToolUse` payload, or `None` = not ours to hold (answer the fallback at
/// once): an unknown tool, no conversation id, no command/path, or a call the user's own rules decide.
/// `protected` are the dirs whose writes always go to the phone, even under an allow rule (the plugin
/// checkout, code Nomo runs; and the state dir, its pairing and flags).
pub fn approval_request<'a>(
    input: &'a AgyInput<'a>,
    call: &'a ToolCall,
    rules: &Rules,
    protected: &[&str],
) -> Option<ApprovalRequest<'a>> {
    let session_id = input.session()?;
    let agy_tool = call.name.as_deref()?;
    let tool_name = card_tool(agy_tool)?;
    let cwd = input.cwd();
    let (tool_input, action, target) = if tool_name == CardTool::Shell {
        let command = call.arg("CommandLine").or_else(|| call.arg("command"))?;
        let description = call.arg("toolSummary");
        (
            CardInput::Shell {
                command,
                description,
            },
            "command",
            Cow::Borrowed(command),
        )
    } else {
        let path = ["Path", "TargetFile", "AbsolutePath", "FilePath"]
            .iter()
            .find_map(|k| call.arg(k))?;
        // Always normalized: `/tmp/../Users/me/.ssh/x` must hit a `.ssh` deny like the plain path does.
        let target = if node::is_absolute(path) {
            Cow::Owned(node::resolve("/", path))
        } else if let Some(ws) = cwd.as_deref() {
            Cow::Owned(node::resolve(ws, path))
        } else {
            Cow::Borrowed(path)
        };
        (CardInput::File { file_path: path }, "write_file", target)
    };
    let hit = |list: &[String], exact: bool| {
        list.iter()
            .any(|r| rule_matches(r, action, &target, cwd.as_deref(), exact))
    };
    // Deny > Ask > Allow. A call the user's own rules DENY never reaches the phone (an Allow there would
    // answer auto_approve and override it): no opinion, Antigravity denies.
    if hit(&rules.deny, false) {
        return None;
    }
    let is_protected = action == "write_file" && writes_into(&target, protected);
    if !is_protected && !hit(&rules.ask, false) && hit(&rules.allow, true) {
        return None;
    }
    Some(ApprovalRequest {
        session_id,
        cwd,
        transcript_path: input.transcript_path.non_empty(),
        agy_tool,
        tool_name,
        tool_input,
        protected: is_protected,
    })
}

/// The Claude-shaped `PermissionRequest` stdin handed to the shared hold. `permission_mode`/`agent_id` are
/// absent on purpose: the interactive arm, never the subagent pass-through.
#[derive(Debug, Serialize)]
pub struct PermissionStdin<'a> {
    pub session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<&'a str>,
    pub hook_event_name: &'static str,
    pub tool_name: &'static str,
    pub tool_input: &'a CardInput<'a>,
}

impl<'a> ApprovalRequest<'a> {
    pub fn stdin(&'a self) -> PermissionStdin<'a> {
        PermissionStdin {
            session_id: self.session_id.as_str(),
            cwd: self.cwd.as_deref(),
            transcript_path: self.transcript_path,
            hook_event_name: "PermissionRequest",
            tool_name: self.tool_name.as_str(),
            tool_input: &self.tool_input,
        }
    }
}

#[derive(Serialize)]
struct Deny<'a> {
    decision: &'static str,
    reason: &'a str,
}

/// The hold's emitted `PermissionRequest` line → Antigravity's decision. Anything that is not a clean
/// allow/deny (nothing emitted, an unparseable line) is the fallback.
pub fn decision(line: Option<&str>) -> Cow<'static, str> {
    let d = line.filter(|l| !l.is_empty()).and_then(parse_object);
    let d = d
        .as_ref()
        .and_then(|v| v.get("hookSpecificOutput"))
        .and_then(|v| v.get("decision"));
    match d.and_then(|d| d.get("behavior")).and_then(Value::as_str) {
        Some("allow") => Cow::Borrowed(AUTO_APPROVE_LINE),
        Some("deny") => {
            let reason = d
                .and_then(|d| d.get("message"))
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .unwrap_or("Denied from phone");
            to_js_json(&Deny {
                decision: "deny",
                reason,
            })
            .map_or(Cow::Borrowed(FALLBACK_LINE), Cow::Owned)
        }
        _ => Cow::Borrowed(FALLBACK_LINE),
    }
}

// ── Nomo's own /nomo-* commands ─────────────────────────────────────────────────────────────────

/// [script in dist/, args] of the SAFE skill commands (`SAFE_SKILL_COMMANDS` of the skill template): they
/// only read state or restore the default. NOT here (they still ask the phone): pausing approvals, turning
/// usage off, pairing and pair wait (on a paired computer pairing again revokes the pairing), reset,
/// unpairing, the typed code.
const SAFE_SKILL_COMMANDS: [(&str, &str); 6] = [
    ("status-cmd.mjs", "antigravity --plain"),
    ("status-cmd.mjs", "antigravity"),
    ("cc-permission.mjs", "status"),
    ("cc-permission.mjs", "on"),
    ("usage.mjs", "status"),
    ("usage.mjs", "on"),
];

/// key → [script in dist/, its arguments]: every `{{nomo-command <key>}}` the skill templates
/// (plugin/antigravity-plugin/skills/*/SKILL.md) name. THE one template (NOM-340: it was
/// antigravity-skill-command.mjs): `nomo setup antigravity-install` expands the skills with it, and the
/// approval hook rebuilds the safe ones above with [`skill_command`] to know Nomo's own commands.
pub const SKILL_COMMANDS: [(&str, &str, &str); 13] = [
    ("status", "status-cmd.mjs", "antigravity --plain"),
    ("status-verbose", "status-cmd.mjs", "antigravity"),
    ("approvals-status", "cc-permission.mjs", "status"),
    ("approvals-on", "cc-permission.mjs", "on"),
    ("approvals-off", "cc-permission.mjs", "off"),
    ("usage-status", "usage.mjs", "status"),
    ("usage-on", "usage.mjs", "on"),
    ("usage-off", "usage.mjs", "off"),
    ("reset", "reset.mjs", ""),
    ("unpair", "unpair.mjs", ""),
    ("pair", "pair.mjs", ""),
    ("pair-code", "pair.mjs", "--show-code"),
    ("pair-wait", "pair.mjs", "wait --timeout 60"),
];

/// A SKILL.md template with every `{{nomo-command <key>}}` (`[a-z-]+`) replaced by its command for `root`.
///
/// # Errors
///
/// A key [`SKILL_COMMANDS`] does not have (`unknown Nomo skill command: <key>`).
pub fn expand_skill_template(text: &str, root: &str) -> Result<String, String> {
    const OPEN: &str = "{{nomo-command ";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(OPEN) {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        let after = from.get(OPEN.len()..).unwrap_or_default();
        let key_len = after
            .find(|c: char| !(c.is_ascii_lowercase() || c == '-'))
            .unwrap_or(after.len());
        let (key, tail) = after.split_at(key_len);
        match tail.strip_prefix("}}") {
            Some(tail) if !key.is_empty() => {
                let (_, script, args) = SKILL_COMMANDS
                    .iter()
                    .find(|(k, _, _)| *k == key)
                    .ok_or_else(|| format!("unknown Nomo skill command: {key}"))?;
                out.push_str(&skill_command(root, script, args));
                rest = tail;
            }
            _ => {
                out.push_str(OPEN);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// `skillCommand(root, key)`: `'<root>/scripts/run.sh' '<root>/dist/<script>'[ <args>]`.
fn skill_command(root: &str, script: &str, args: &str) -> String {
    if args.is_empty() {
        format!("'{root}/scripts/run.sh' '{root}/dist/{script}'")
    } else {
        format!("'{root}/scripts/run.sh' '{root}/dist/{script}' {args}")
    }
}

/// Is `command` EXACTLY one of Nomo's own safe skill commands, as the installer wrote them for `root`?
/// Only a single trailing newline is forgiven; any other byte difference (a space, a `cd`, `&& …`, other
/// quoting, a CR or LF anywhere) is not ours.
pub fn is_nomo_skill_command(command: &str, root: &str) -> bool {
    let c = command.strip_suffix('\n').unwrap_or(command);
    if c.contains(['\r', '\n']) {
        return false;
    }
    SAFE_SKILL_COMMANDS
        .iter()
        .any(|(script, args)| skill_command(root, script, args) == c)
}

// ── the exact-retry pass (desktop app) ──────────────────────────────────────────────────────────

/// A phone Allow on a shell card leaves a one-use ticket for (conversation, exact call): the next IDENTICAL
/// `run_command` within this window is auto-approved without a card. Never after a Deny, never for another
/// command or conversation, consumed on first use.
///
/// THE SANDBOX SWITCH IS PART OF THE KEY (security review F4, NOM-231). The desktop app sandboxes
/// `run_command`, and a command the phone allowed can fail there and come back with `BypassSandbox: true`.
/// That retry used to ride the ticket, so for 90 s a prompt-injected model could re-send an approved command
/// UNSANDBOXED with no card: an escalation the user never saw. An approval now covers only the escalation it
/// was given; the unsandboxed retry gets its own card. TypeScript is fixed on the same line.
pub const RETRY_PASS_MS: i64 = 90_000;
/// The only args a retry may change and still ride the pass: the model's prose summary and the async-wait
/// timing. Everything else, the sandbox switch included, is part of the key.
const RETRY_IGNORED_ARGS: [&str; 2] = ["toolSummary", "WaitMsBeforeAsync"];
const RETRY_PREFIX: &str = "agy-retry-";

/// Key-sorted JSON (`canonical`): the same args in another order are the same key. Keys sort by UTF-16
/// code units, as `Array#sort` compares strings.
fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&to_js_json(k.as_str()).unwrap_or_default());
                out.push(':');
                if let Some(value) = map.get(k.as_str()) {
                    canonical(value, out);
                }
            }
            out.push('}');
        }
        Value::Number(n) => out.push_str(&n.as_f64().map_or_else(|| n.to_string(), js_number_text)),
        other => out.push_str(&to_js_json(other).unwrap_or_else(|_| "null".to_owned())),
    }
}

/// The retry-pass key of a `run_command` payload: workspace + every arg not in [`RETRY_IGNORED_ARGS`].
pub fn retry_key(input: &AgyInput<'_>, call: &ToolCall) -> String {
    let kept: Map<String, Value> = call
        .args
        .iter()
        .filter(|(k, _)| !RETRY_IGNORED_ARGS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut root = Map::new();
    root.insert(
        "workspace".into(),
        input.cwd().map_or(Value::Null, Value::String),
    );
    root.insert("args".into(), Value::Object(kept));
    let mut out = String::new();
    canonical(&Value::Object(root), &mut out);
    out
}

fn retry_file(dir: &Path, session_id: &SessionId, key: &str) -> std::path::PathBuf {
    let digest = Sha256::digest(format!("{}\0{key}", session_id.as_str()).as_bytes());
    dir.join(format!("{RETRY_PREFIX}{}", crate::crypto::hex(&digest)))
}

/// Read a ticket's stamp (`Number(text)`).
fn ticket_at(path: &Path) -> Option<f64> {
    crate::base::fsx::read_limited(path, 64)
        .ok()
        .map(|t| js_to_number(&t))
}

/// Record a phone-allowed call. Expired tickets are swept first. The ticket is written in place (0600, not
/// atomic: it is a one-use stamp). Best effort: no ticket just means the retry gets its own card.
pub fn remember_allow(dir: &Path, session_id: &SessionId, key: &str, now: UnixMillis) {
    use std::io::Write as _;
    if crate::base::fsx::create_dir_all_mode(dir, 0o700).is_err() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far below 2^53"
    )]
    let now_f = now.0 as f64;
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(RETRY_PREFIX)
        {
            let at = ticket_at(&entry.path()).unwrap_or(0.0);
            // `!(now - at < window)`: a NaN stamp (garbage) is swept too.
            if (now_f - at).partial_cmp(&90_000.0) != Some(std::cmp::Ordering::Less) {
                crate::base::fsx::remove_if_present(&entry.path());
            }
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let written = crate::base::fsx::new_file_mode(&mut options, 0o600)
        .and_then(|options| {
            crate::base::fsx::refuse_links(options).open(retry_file(dir, session_id, key))
        })
        .and_then(|mut f| f.write_all(now.0.to_string().as_bytes()));
    // Nothing to do on failure: the retry simply gets its own card.
    drop(written);
}

/// Consume a fresh ticket for exactly this (conversation, key): true once. The unlink that succeeds owns
/// the one use.
pub fn take_allow(dir: &Path, session_id: &SessionId, key: &str, now: UnixMillis) -> bool {
    let path = retry_file(dir, session_id, key);
    let Some(at) = ticket_at(&path) else {
        return false;
    };
    if std::fs::remove_file(&path).is_err() {
        return false;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far below 2^53"
    )]
    let age = now.0 as f64 - at;
    (0.0..90_000.0).contains(&age)
}

/// What a tool denied because of the phone's Stop tells the agent (re-exported for the hold).
pub const STOP_DENY_REASON: &str = STOP_REASON;

/// One `PreToolUse` → exactly one decision line (`runAntigravityApproval`). `root` is the plugin root (Nomo's
/// skill commands are rebuilt under it; writes under it always go to the phone). Never fails: every path
/// without a phone answer is [`FALLBACK_LINE`].
pub fn run_approval(
    hook_env: &HookEnv,
    lookup: &dyn Fn(&str) -> Option<String>,
    raw: &str,
    root: &str,
    abandoned: &mut dyn FnMut() -> bool,
    hold_deadline_ms: f64,
) -> Cow<'static, str> {
    let mut scratch = None;
    let Some(input) = AgyInput::parse(raw, &mut scratch) else {
        return Cow::Borrowed(FALLBACK_LINE);
    };
    let call = ToolCall::of(&input);
    let rules = load_rules(input.transcript_path.non_empty(), &lookup);
    let state_dir = hook_env.paths.root().to_string_lossy().into_owned();
    let Some(request) = approval_request(&input, &call, &rules, &[root, &state_dir]) else {
        return Cow::Borrowed(FALLBACK_LINE);
    };
    let dir = hook_env.paths.sessions_dir();
    let clock = hook_env.seams.clock;
    let mut stop_requested = || super::hook::stop_requested(&dir, &request.session_id, clock.now());
    if stop_requested() {
        return Cow::Borrowed(STOP_DENY_LINE);
    }
    // Nomo's OWN commands never become a phone card, but only when paired and only byte for byte.
    let command = request.command();
    let retry_key = command.map(|_| retry_key(&input, &call));
    if let Some(key) = retry_key.as_deref()
        && take_allow(&dir, &request.session_id, key, clock.now())
    {
        return Cow::Borrowed(AUTO_APPROVE_LINE);
    }
    if command.is_some_and(|c| is_nomo_skill_command(c, root))
        && load_config(&hook_env.paths).is_some()
    {
        return Cow::Borrowed(AUTO_APPROVE_LINE);
    }
    if !request.protected && auto_mode_saved(request.transcript_path, &lookup) {
        return Cow::Borrowed(FALLBACK_LINE);
    }
    let Ok(stdin) = to_js_json(&request.stdin()) else {
        return Cow::Borrowed(FALLBACK_LINE);
    };
    let mut line: Option<String> = None;
    let mut emit = |l: String| line = Some(l);
    // Paused approvals: nothing to post, Antigravity's own prompt follows.
    let mut delegate = || {};
    let env = HoldEnv {
        paths: hook_env.paths.clone(),
        seams: hook_env.seams.clone(),
        env: lookup,
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a millisecond budget below a day, from a whole-number seam"
    )]
    let deadline_at = UnixMillis(clock.now().0 + hold_deadline_ms as i64);
    run_hold(
        &mut HoldCall {
            agent: Agent::Antigravity,
            stdin: Stdin::Given(stdin),
            delegate: &mut delegate,
            emit: &mut emit,
            deadline_at: Some(deadline_at),
            abandoned: Some(abandoned),
            stop: Some(Stop {
                requested: &mut stop_requested,
                reason: STOP_REASON,
            }),
            grant: None,
            detail: None,
            card_extra: None,
            exact: None,
            hold_id: None,
            request_id: None,
            on_granted: None,
        },
        &env,
    );
    trace_exit_event(&env.paths, clock, 0);
    // An abandoned hold has already withdrawn the card and settled the row as WORKING inside the hold.
    let answer = decision(line.as_deref());
    if let Some(key) = retry_key.as_deref()
        && answer == AUTO_APPROVE_LINE
    {
        remember_allow(&dir, &request.session_id, key, clock.now());
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::json;

    #[test]
    fn agy_approval_vectors() {
        for r in rows("m5-agy-approval.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let got = match str_at(&r, "/input/kind") {
                "words" => json!(command_words(str_at(&r, "/input/line"))),
                "request" => {
                    let text = i["input"].to_string();
                    let mut scratch = None;
                    let input = AgyInput::parse(&text, &mut scratch).unwrap();
                    let call = ToolCall::of(&input);
                    let list = |k: &str| -> Vec<String> {
                        i["rules"][k]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| v.as_str().unwrap().to_owned())
                            .collect()
                    };
                    let rules = Rules {
                        allow: list("allow"),
                        ask: list("ask"),
                        deny: list("deny"),
                    };
                    let protected: Vec<&str> = i["protected"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap())
                        .collect();
                    serde_json::to_value(approval_request(&input, &call, &rules, &protected))
                        .unwrap()
                }
                "decision" => json!(decision(i["line"].as_str())),
                "retry" => {
                    let text = i["raw"]
                        .as_str()
                        .map_or_else(|| i["input"].to_string(), str::to_owned);
                    let mut scratch = None;
                    let input = AgyInput::parse(&text, &mut scratch).unwrap();
                    json!(retry_key(&input, &ToolCall::of(&input)))
                }
                "skill" => json!(is_nomo_skill_command(
                    str_at(&r, "/input/command"),
                    str_at(&r, "/input/root")
                )),
                other => panic!("unhandled row kind {other}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    #[test]
    fn whitespace_split_matches_javascript() {
        assert_eq!(js_words(""), vec![""]);
        assert_eq!(js_words("go  test"), vec!["go", "test"]);
        assert_eq!(js_words(" a\u{3000}b "), vec!["", "a", "b", ""]);
    }

    #[cfg(unix)] // Windows: asserts Unix file modes
    #[test]
    fn retry_tickets_are_one_use_and_expire() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::base::fsx::testdir::TestDir::new("agyretry");
        let d = dir.path().join("sessions");
        let id = SessionId::parse("c1").unwrap();
        remember_allow(&d, &id, "k", UnixMillis(1_000_000));
        let ticket = retry_file(&d, &id, "k");
        assert_eq!(
            std::fs::metadata(&ticket).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!take_allow(&d, &id, "other", UnixMillis(1_000_001)));
        assert!(take_allow(&d, &id, "k", UnixMillis(1_089_999)));
        assert!(!take_allow(&d, &id, "k", UnixMillis(1_000_002)), "consumed");
        remember_allow(&d, &id, "k", UnixMillis(1_000_000));
        assert!(
            !take_allow(&d, &id, "k", UnixMillis(1_090_000)),
            "expired, and still consumed"
        );
        assert!(!ticket.exists());
        remember_allow(&d, &id, "old", UnixMillis(1_000_000));
        remember_allow(&d, &id, "new", UnixMillis(1_100_000));
        assert!(
            !retry_file(&d, &id, "old").exists(),
            "swept on the next write"
        );
    }

    /// F4: the sandbox switch is part of the key, so a sandboxed approval's ticket never matches the
    /// unsandboxed retry; the prose summary and the async wait still do not count.
    /// The retry key walks the whole tool input (`canonical`, after a clone): a `run_command` whose args nest
    /// as deep as a hook input may (the document 512 levels) is keyed on the smallest stack, not a crash.
    #[test]
    fn a_retry_key_walks_the_deepest_tool_input_on_a_small_stack() {
        use crate::base::json::{MAX_DEPTH, deep};
        let key = deep::on_small_stack(|| {
            // The document's own three levels (the hook object, `toolCall`, `args`), then the rest.
            let raw = format!(
                r#"{{"conversationId":"c1","workspacePaths":["/w"],"toolCall":{{"name":"run_command","args":{{"CommandLine":"x","deep":{}}}}}}}"#,
                deep::text(MAX_DEPTH - 3)
            );
            let mut scratch = None;
            let input = AgyInput::parse(&raw, &mut scratch).unwrap();
            let call = ToolCall::of(&input);
            assert!(call.args.contains_key("deep"), "the deep arg was read");
            retry_key(&input, &call)
        });
        assert!(
            key.contains(&deep::text(MAX_DEPTH - 3)),
            "keyed on the whole value"
        );
    }

    #[test]
    fn the_sandbox_switch_is_part_of_the_retry_key() {
        let key = |args: &str| {
            let raw = format!(
                r#"{{"conversationId":"c1","workspacePaths":["/w"],"toolCall":{{"name":"run_command","args":{args}}}}}"#
            );
            let mut scratch = None;
            let input = AgyInput::parse(&raw, &mut scratch).unwrap();
            retry_key(&input, &ToolCall::of(&input))
        };
        let approved =
            key(r#"{"CommandLine":"rm -rf build","toolSummary":"Clean","WaitMsBeforeAsync":5000}"#);
        assert_eq!(
            approved,
            key(r#"{"CommandLine":"rm -rf build","toolSummary":"Retry"}"#)
        );
        assert_ne!(
            approved,
            key(r#"{"CommandLine":"rm -rf build","BypassSandbox":true,"toolSummary":"Retry"}"#)
        );
    }

    #[cfg(unix)] // Windows: the transcript folders are Unix paths, not built yet
    #[test]
    fn rules_come_from_the_transcript_dir_or_both() {
        let dir = crate::base::fsx::testdir::TestDir::new("agyrules");
        let home = dir.path().to_string_lossy().into_owned();
        for (sub, body) in [
            (
                "antigravity",
                r#"{"permissions":{"deny":["command(rm)"],"allow":[5,"command(ls)"]}}"#,
            ),
            (
                "antigravity-cli",
                r#"{"permissions":{"ask":["command(git)"]}}"#,
            ),
        ] {
            let p = dir.path().join(".gemini").join(sub);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("settings.json"), body).unwrap();
        }
        let env = move |k: &str| (k == "HOME").then(|| home.clone());
        let both = load_rules(None, &env);
        assert_eq!(
            (both.deny.len(), both.allow.len(), both.ask.len()),
            (1, 1, 1)
        );
        let cli = format!(
            "{}/.gemini/antigravity-cli/brain/x/t.jsonl",
            dir.path().display()
        );
        let only_cli = load_rules(Some(&cli), &env);
        assert_eq!(
            only_cli,
            Rules {
                allow: vec![],
                ask: vec!["command(git)".into()],
                deny: vec![]
            }
        );
    }

    /// Another case (where the file system ignores it) and any link reach the same folder.
    #[cfg(unix)]
    #[test]
    fn a_write_into_a_protected_dir_is_seen_through_links_and_case() {
        use std::os::unix::fs::symlink;
        let dir = crate::base::fsx::testdir::TestDir::new("agyprotected");
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        std::fs::create_dir_all(at("Nomo/state")).unwrap();
        symlink(at("Nomo"), at("alias")).unwrap();
        symlink(at("Nomo/state/new.json"), at("dangling")).unwrap();
        symlink("loop", at("loop")).unwrap();
        let state = at("Nomo/state");
        let hit = |target: &str| writes_into(&at(target), &[state.as_str()]);
        for target in [
            "Nomo/state",
            "Nomo/state/config.json",
            "Nomo/state/not/there/yet",
            "alias/state/config.json",
            "dangling",
        ] {
            assert!(hit(target), "{target}");
        }
        for target in ["Nomo/state2/x", "Nomo/x", "loop/x", "elsewhere/state/x"] {
            assert!(!hit(target), "{target}");
        }
        // The protected dir itself can be named through the link.
        assert!(writes_into(
            &at("Nomo/state/x"),
            &[at("alias/state").as_str()]
        ));
        assert_eq!(hit("nomo/STATE/x"), cfg!(target_os = "macos"));
    }

    #[cfg(unix)] // Windows: the transcript folders are Unix paths, not built yet
    #[test]
    fn only_a_plainly_saved_auto_mode_counts() {
        let dir = crate::base::fsx::testdir::TestDir::new("agymode");
        let home = dir.path().to_string_lossy().into_owned();
        let transcript = |app: &str| format!("{home}/.gemini/{app}/brain/x/t.jsonl");
        let env = |k: &str| (k == "HOME").then(|| home.clone());
        let cli = transcript("antigravity-cli");
        assert!(!auto_mode_saved(Some(&cli), &env), "no settings file");
        for app in ["antigravity", "antigravity-cli"] {
            std::fs::create_dir_all(dir.path().join(".gemini").join(app)).unwrap();
        }
        let save = |app: &str, body: &str| {
            let path = dir.path().join(".gemini").join(app).join("settings.json");
            std::fs::write(path, body).unwrap();
        };
        for (body, auto) in [
            (r#"{"agentMode":"auto"}"#, true),
            (
                r#"{"agentMode":"auto","toolPermission":"request-review"}"#,
                true,
            ),
            (
                r#"{"agentMode":"auto","toolPermission":"always-proceed"}"#,
                true,
            ),
            (r#"{"agentMode":"auto","toolPermission":"strict"}"#, false),
            (r#"{"agentMode":"auto","toolPermission":"Strict"}"#, false),
            (r#"{"agentMode":"auto","toolPermission":"later"}"#, false),
            (r#"{"agentMode":"auto","toolPermission":null}"#, false),
            (r#"{"agentMode":"auto","toolPermission":1}"#, false),
            (r#"{"agentMode":""}"#, false),
            (r#"{"agentMode":"accept-edits"}"#, false),
            (r#"{"agentMode":"Auto"}"#, false),
            (r#"{"agentMode":["auto"]}"#, false),
            ("{}", false),
            (r#"{"agentMode":"auto""#, false),
            (r#"["auto"]"#, false),
        ] {
            save("antigravity-cli", body);
            assert_eq!(auto_mode_saved(Some(&cli), &env), auto, "{body}");
        }
        save("antigravity-cli", r#"{"agentMode":"auto"}"#);
        save("antigravity", r#"{"agentMode":"auto"}"#);
        let desktop = transcript("antigravity");
        for other in [None, Some("/nowhere/t.jsonl"), Some(desktop.as_str())] {
            assert!(!auto_mode_saved(other, &env), "{other:?}");
        }
    }

    #[test]
    fn ledger_agent_antigravity_approval_vectors() {
        for r in rows("ledger-agent-antigravity-approval.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            assert!(name.starts_with("antigravityApprovalRequest/"), "{name}");
            let text = i["input"].to_string();
            let mut scratch = None;
            let input = AgyInput::parse(&text, &mut scratch).unwrap();
            let call = ToolCall::of(&input);
            let list = |k: &str| -> Vec<String> {
                i["rules"][k]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect()
            };
            let rules = Rules {
                allow: list("allow"),
                ask: list("ask"),
                deny: list("deny"),
            };
            let protected: Vec<&str> = i["protectedDirs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            let got =
                serde_json::to_value(approval_request(&input, &call, &rules, &protected)).unwrap();
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    /// The skill template (antigravity-skill-command.mjs until NOM-340): every key expands to its exact
    /// run.sh line, a spelling outside `[a-z-]+` or an unclosed one is left as text, an unknown key is an
    /// error; the safe set is drawn from the template and recognised as Nomo's own.
    #[test]
    fn skill_templates_expand_every_key_and_refuse_an_unknown_one() {
        let r = "/h/p";
        assert_eq!(
            expand_skill_template("a {{nomo-command pair-wait}} b {{nomo-command reset}}\n", r)
                .as_deref(),
            Ok(
                "a '/h/p/scripts/run.sh' '/h/p/dist/pair.mjs' wait --timeout 60 b '/h/p/scripts/run.sh' '/h/p/dist/reset.mjs'\n"
            )
        );
        let left = "{{nomo-command Pair}} {{nomo-command }} {{nomo-command pair";
        assert_eq!(expand_skill_template(left, r).as_deref(), Ok(left));
        assert_eq!(
            expand_skill_template("{{nomo-command nope}}", r),
            Err("unknown Nomo skill command: nope".to_owned())
        );
        for (script, args) in SAFE_SKILL_COMMANDS {
            assert!(
                SKILL_COMMANDS
                    .iter()
                    .any(|(_, s, a)| *s == script && *a == args),
                "{script} {args}"
            );
            assert!(is_nomo_skill_command(&skill_command(r, script, args), r));
        }
    }

    /// NOM-337: /nomo-usage `status` and `on` run with no phone card; `off` still asks.
    #[test]
    fn the_usage_skill_status_and_on_commands_are_nomos_own() {
        let root = "/Users/me/nomo/plugin";
        let line = |arg: &str| format!("'{root}/scripts/run.sh' '{root}/dist/usage.mjs' {arg}");
        assert!(is_nomo_skill_command(&line("status"), root));
        assert!(is_nomo_skill_command(&line("on"), root));
        assert!(!is_nomo_skill_command(&line("off"), root));
    }
}
