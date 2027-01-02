//! Answering a Devin `PermissionRequest` (and Devin's `ask_user_question`) from the phone: the Claude-shaped
//! stdin handed to the shared hold, Nomo's own skill commands, the lifecycle guard, the Always-allow
//! session grants, and the translation of the hold's decision line into Devin's wire
//! (`core/devin-approval.ts`).
//!
//! THE WIRE (verified against devin 3000.11.234, docs/devin-spike-2026-11-07.md):
//! `{"decision":"approve"}` runs the tool; `{"decision":"block","reason":"…"}` denies it and the agent sees
//! the reason; no output + exit 0 is no opinion (Devin's own prompt decides). FAIL-OPEN: every path without
//! a phone answer prints NOTHING.
//!
//! QUESTIONS (spikes F3/F4, via `devin acp`): mapped to Claude's `AskUserQuestion` card so the phone's
//! picker and the hold's answer/release rules apply unchanged. Devin parses `updatedInput.answers` and then
//! IGNORES it, so the answer goes back as a BLOCK whose reason states it; the model continues with it.
//!
//! ALWAYS ALLOW IS NOMO-SIDE (spikes A/B): a hook can only approve/block ONE call, and a rule written into
//! Devin's config applies only from the NEXT session. So an Always-allow tap stores a grant in
//! `<sessions>/<id>.devin-allow` (0600) and the next matching request in that session is approved at once,
//! even while approvals are paused. A plain shell command of an INERT tool grants its command NAME
//! (word-complete, `touch` ≠ `touchy`); anything else grants only its exact text, so `touch a && rm -rf ~`
//! always goes to the phone. Any other tool is granted whole. A grant only ever applies on a PAIRED
//! computer; it is deleted on `SessionEnd` and when the helper retires the row.
//!
//! NOMO'S OWN COMMANDS: on a paired computer the `exec` of one of Nomo's SAFE skill commands (status,
//! approvals on|status) is approved at once, byte for byte. Anything that pairs, unpairs, resets,
//! uninstalls or touches Nomo's state is never approved by a grant: on a paired computer `pair` revokes the
//! pairing, so a prompt-injected agent could cut the phone off.

use std::borrow::Cow;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

use super::hook::{ASK_TOOL, DevinInput};
use crate::agents::Agent;
use crate::base::clock::UnixMillis;
use crate::base::config::load_config;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{
    array_index, from_json_text, js_number_text, js_property_order, parse_object, to_js_json,
};
use crate::base::jsstr::utf16_len;
use crate::hold::grant::grant_entry;
use crate::hold::run::{HoldCall, HoldEnv, Stdin, run_hold, trace_exit_event};
use crate::hook::HookEnv;
use crate::session::SessionId;

/// Devin honours `"timeout": 86400` (a 610 s hold was answered and the tool ran).
pub const APPROVAL_TIMEOUT_S: u32 = 86_400;
/// The hold's own deadline (T − 600 s) sits strictly inside the entry's cap (T − 300 s), inside T.
pub const HOLD_DEADLINE_MS: u32 = (APPROVAL_TIMEOUT_S - 600) * 1000;
pub const ENTRY_CAP_MS: u32 = (APPROVAL_TIMEOUT_S - 300) * 1000;

/// The approve line.
pub const APPROVE: &str = r#"{"decision":"approve"}"#;

/// The question's card tool: Claude's, so the phone's picker and the hold's release rule apply.
pub const QUESTION_CARD_TOOL: &str = "AskUserQuestion";

/// Longest answer reason handed to Devin, in UTF-16 units. Over it → no opinion (Devin's own question
/// card), never a sliced answer.
pub const ANSWER_REASON_MAX: usize = 2000;

const QUESTION_DENIED: &str =
    "The user chose not to answer from their phone; continue without asking again or ask in chat.";
const DENIED_FROM_PHONE: &str = "Denied from phone";

/// Devin tool → the card name the phone already draws (`shell` as a command, the file for Write/Edit/Read,
/// the URL for `WebFetch`). Every other tool keeps its raw name.
fn card_tool(tool: &str) -> &str {
    match tool {
        "exec" => "shell",
        "write" => "Write",
        "edit" => "Edit",
        "read" => "Read",
        "webfetch" => "WebFetch",
        other => other,
    }
}

/// The Claude-shaped request the shared hold receives. Key order is the stdin's (part of the bytes).
#[derive(Debug, Serialize)]
pub struct PermissionStdin<'a> {
    pub session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<&'a str>,
    pub hook_event_name: &'static str,
    pub tool_name: &'a str,
    pub tool_input: Map<String, Value>,
}

impl PermissionStdin<'_> {
    pub fn is_question(&self) -> bool {
        self.tool_name == QUESTION_CARD_TOOL
    }

    /// `tool_input.command` when it is a string, else `""`.
    pub fn command(&self) -> &str {
        self.tool_input
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
    }

    /// The exact stdin text (`JSON.stringify`).
    ///
    /// # Errors
    ///
    /// Only if a value cannot be serialised (a parsed one always can).
    pub fn to_json(&self) -> Result<String, crate::base::json::JsonError> {
        to_js_json(self)
    }
}

/// `tool_input` when it is a plain object (arrays and everything else read as `{}`), with `JSON.parse`
/// parity (key order, duplicate keys, number text).
fn tool_input_object(raw: Option<&serde_json::value::RawValue>) -> Map<String, Value> {
    raw.and_then(|r| parse_object(r.get())).unwrap_or_default()
}

/// Devin's `ask_user_question` input → Claude's `AskUserQuestion` shape (`multi_select` → `multiSelect`).
/// Non-object questions and options are dropped; an absent `question`/`label` stays absent.
pub fn question_input(tool_input: &Map<String, Value>) -> Map<String, Value> {
    let questions: Vec<Value> = tool_input
        .get("questions")
        .and_then(Value::as_array)
        .map_or_default(|qs| {
            qs.iter()
                .filter_map(Value::as_object)
                .map(|q| {
                    let mut out = Map::new();
                    if let Some(question) = q.get("question") {
                        out.insert("question".into(), question.clone());
                    }
                    if let Some(header) = q.get("header").filter(|h| h.is_string()) {
                        out.insert("header".into(), header.clone());
                    }
                    let options: Vec<Value> = q
                        .get("options")
                        .and_then(Value::as_array)
                        .map_or_default(|os| {
                            os.iter()
                                .filter_map(Value::as_object)
                                .map(|o| {
                                    let mut opt = Map::new();
                                    if let Some(label) = o.get("label") {
                                        opt.insert("label".into(), label.clone());
                                    }
                                    if let Some(d) = o.get("description").filter(|d| d.is_string())
                                    {
                                        opt.insert("description".into(), d.clone());
                                    }
                                    Value::Object(opt)
                                })
                                .collect()
                        });
                    out.insert("options".into(), Value::Array(options));
                    out.insert(
                        "multiSelect".into(),
                        Value::Bool(q.get("multi_select") == Some(&Value::Bool(true))),
                    );
                    Value::Object(out)
                })
                .collect()
        });
    let mut out = Map::new();
    out.insert("questions".into(), Value::Array(questions));
    out
}

/// The Claude-shaped stdin for one Devin `PermissionRequest`, or the `PreToolUse` of Devin's question, or
/// `None` = not ours to hold (no opinion at once). The question arrives on `PreToolUse` only (it fires no
/// `PermissionRequest`), and nothing else does. `permission_mode`/`agent_id` are absent on purpose: the
/// interactive arm.
pub fn permission_stdin<'a>(
    input: &'a DevinInput<'a>,
    cwd: Option<&'a str>,
) -> Option<PermissionStdin<'a>> {
    let session_id = input.session_id.non_empty()?;
    super::super::hook_safe_id(session_id)?;
    let tool = input.tool_name.non_empty()?;
    let is_question = tool == ASK_TOOL;
    if is_question != (input.hook_event_name.get() == Some("PreToolUse")) {
        return None;
    }
    let raw_input = tool_input_object(input.tool_input);
    Some(PermissionStdin {
        session_id,
        cwd: cwd.filter(|c| !c.is_empty()),
        hook_event_name: "PermissionRequest",
        tool_name: if is_question {
            QUESTION_CARD_TOOL
        } else {
            card_tool(tool)
        },
        tool_input: if is_question {
            question_input(&raw_input)
        } else {
            raw_input
        },
    })
}

// ── Nomo's own /nomo-* commands ─────────────────────────────────────────────────────────────────

/// The plugin skills' search of Devin's plugin cache; the installer's skills put the one quoted checkout
/// path in its place.
const PLUGIN_CACHE_GLOB: &str = "\"$HOME\"/.local/share/devin/cli/plugins/cache/*nomo*/*/plugin";

/// [entry, args] of the SAFE skill commands: they only read state or restore the default. NOT here (they
/// still ask the phone): pausing approvals, turning usage off, pairing and pair wait, reset, unpairing, the
/// typed pairing code.
const SAFE_SKILL_COMMANDS: [(&str, &str); 5] = [
    ("status-cmd", "devin"),
    ("cc-permission", "status"),
    ("cc-permission", "on"),
    ("usage", "status"),
    ("usage", "on"),
];

/// The shim fallback's test: 2.5.5's skills exec the shim only when it is this user's own file (D98).
const SHIM_TEST: &str = "[ -x \"$NOMOS\" ] && [ -O \"$NOMOS\" ]";
/// Before D98: a skill `nomo-ai --devin` wrote earlier stays as it was until the installer runs again, and is
/// still Nomo's own command (it was auto-allowed then; the shim it falls back to sits in the 0700 state folder).
const SHIM_TEST_BEFORE_D98: &str = "[ -x \"$NOMOS\" ]";

/// The exact line a Devin skill runs for `script args`, searching `search` (the plugin-cache glob, or a
/// quoted checkout path), then the hook-shim fallback guarded by `shim_test`. With [`SHIM_TEST`] it mirrors
/// plugin/devin-skills byte for byte.
fn skill_command(
    search: &str,
    script: &str,
    args: &str,
    reinstall: &str,
    shim_test: &str,
) -> String {
    let a = if args.is_empty() {
        String::new()
    } else {
        format!(" {args}")
    };
    format!(
        "/bin/sh -c 'NOMOS=\"$HOME/.config/cc-status/hook-shim.sh\"; for NOMOR in {search}; do [ -x \"$NOMOR/scripts/run.sh\" ] && [ -f \"$NOMOR/dist/{script}.mjs\" ] && exec \"$NOMOR/scripts/run.sh\" \"$NOMOR/dist/{script}.mjs\"{a}; done; {shim_test} && exec \"$NOMOS\" {script}{a}; echo \"Nomo could not find its installed files - {reinstall}\"; exit 1'"
    )
}

/// Is `command` EXACTLY one of Nomo's safe skill commands, the Devin plugin's (plugin-cache search) or the
/// installer's (this checkout, `root`)? Only a single trailing newline is forgiven; any other byte
/// difference (`&& …`, `;`, a redirect, a CR/LF, other quoting, another script) is not ours.
pub fn is_skill_command(command: &str, root: &str) -> bool {
    let c = command.strip_suffix('\n').unwrap_or(command);
    if c.contains(['\r', '\n']) {
        return false;
    }
    let quoted_root = format!("\"{root}\"");
    SAFE_SKILL_COMMANDS.iter().any(|(script, args)| {
        [SHIM_TEST, SHIM_TEST_BEFORE_D98].iter().any(|shim_test| {
            skill_command(
                PLUGIN_CACHE_GLOB,
                script,
                args,
                "reinstall: devin plugins install KarrixLee/nomo",
                shim_test,
            ) == c
                || skill_command(
                    &quoted_root,
                    script,
                    args,
                    "re-run: bunx nomo-ai --devin",
                    shim_test,
                ) == c
        })
    })
}

/// Only `command`, plus at most Devin Desktop's `workdir`: any other key (an env, a shell) could change
/// what runs.
fn only_command_keys(tool_input: &Map<String, Value>) -> bool {
    tool_input.keys().all(|k| k == "command" || k == "workdir")
}

/// An `exec` that is only Nomo's own skill command.
pub fn is_own_exec(request: &PermissionStdin<'_>, root: &str) -> bool {
    request.tool_name == "shell"
        && request
            .tool_input
            .get("command")
            .is_some_and(Value::is_string)
        && only_command_keys(&request.tool_input)
        && is_skill_command(request.command(), root)
}

// ── the lifecycle guard ─────────────────────────────────────────────────────────────────────────

/// JavaScript's `\s` (base/jsstr.rs), spelled out: `regex` is built without Unicode class tables, and its
/// `\s` would differ (U+0085, U+FEFF) anyway. `\b` and `\w` are ASCII in a JavaScript regex without `u`.
const JS_S: &str = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";

/// Commands that pair, unpair, reset, disable or uninstall Nomo, or touch its state: the CLI (`nomo pair`,
/// `bunx nomo-ai pair`, `nomo-ai --uninstall`), a host's plugin disable/uninstall, the hook shim, a skill's
/// dist script, any path under `cc-status` (pairing keys, the no-hold flag) or `~/.nomo/`. Deliberately
/// broad: a false positive only means the phone asks. ponytail: a regex, not a shell (globs such as
/// `nomo pa?r` slip; the INERT allowlist is what keeps those from ever being name grants).
static LIFECYCLE: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        format!(r"(?-u:\b)nomo(?:-ai)?(?:@[0-9A-Za-z_.-]+)?{JS_S}+(?:pair|unpair|reset|uninstall)(?-u:\b)"),
        r"--uninstall(?-u:\b)".to_owned(),
        r"(?-u:\b)(?:uninstall|disable|remove)(?-u:\b)[^;&|\n]*nomo".to_owned(),
        format!(r"hook-shim\.sh{JS_S}+(?:pair|unpair|reset)(?-u:\b)"),
        r"(?-u:\b)(?:pair|unpair|reset)\.mjs(?-u:\b)".to_owned(),
        "cc-status".to_owned(),
        format!(r"/\.nomo(?:/|{JS_S}|\z)"),
    ]
    .iter()
    .map(|p| constant_regex(p))
    .collect()
});

#[expect(
    clippy::expect_used,
    reason = "the patterns are constants that compile; tests::the_lifecycle_patterns_compile runs every one"
)]
fn constant_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("constant pattern compiles")
}

/// Matched after dropping quotes and backslashes and lowercasing (`nomo 'pair'`, `NOMO p\air`).
pub fn is_nomo_lifecycle_command(command: &str) -> bool {
    let c: String = command
        .chars()
        .filter(|ch| !matches!(ch, '\'' | '"' | '\\'))
        .collect::<String>()
        .to_lowercase();
    LIFECYCLE.iter().any(|re| re.is_match(&c))
}

/// The lifecycle check of a request: its command and its `workdir` (`touch no-hold` run inside cc-status).
pub fn request_touches_lifecycle(request: &PermissionStdin<'_>) -> bool {
    let workdir = request
        .tool_input
        .get("workdir")
        .and_then(Value::as_str)
        .unwrap_or("");
    request.tool_name == "shell"
        && is_nomo_lifecycle_command(&format!("{} {workdir}", request.command()))
}

// ── Always allow (session grants) ───────────────────────────────────────────────────────────────

/// A grant: a whole tool, a command NAME (`prefix`) or an exact command text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Grant<'a> {
    pub tool: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact: Option<&'a str>,
}

/// The ONLY commands a name grant can cover: inert tools whose arguments cannot run code, and only as the
/// bare word (`./ls` is another program). Everything else (shells, interpreters, any tool that can run code
/// through an argument or a project file: `git -c core.fsmonitor=…`, `rg --pre`, `make`, …) gets an
/// exact-text grant. An allowlist because a blocklist of code-running tools can never be complete
/// (2026-11-14 audit L3). Left out on purpose: cp/mv/uniq/tree (can overwrite a dotfile or a git hook), rm
/// (destructive), sort (`--compress-program`), diff (platform flags vary).
const INERT_COMMANDS: [&str; 17] = [
    "ls", "cat", "head", "tail", "wc", "touch", "mkdir", "grep", "echo", "pwd", "which", "file",
    "stat", "du", "cut", "tr", "jq",
];

/// `^[A-Za-z0-9_./-]+( [^;&|$<>(){}\n` + backtick + `]*)?$`: a name, then arguments with no shell operator, substitution,
/// redirect or newline. ponytail: not a shell parser; anything it is unsure of is not plain (asks the
/// phone).
fn is_plain_command(command: &str) -> bool {
    let (name, args) = match command.split_once(' ') {
        Some((name, args)) => (name, Some(args)),
        None => (command, None),
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-'))
        && args.is_none_or(|a| {
            !a.contains([';', '&', '|', '`', '$', '<', '>', '(', ')', '{', '}', '\n'])
        })
}

/// Can a NAME grant cover this exec at all? An inert bare command, plain, with no glob (`cat
/// ~/.config/cc-*` reaches Nomo's state without spelling it) and no Devin Desktop `workdir`.
fn name_grantable(name: &str, tool_input: &Map<String, Value>) -> bool {
    let command = tool_input
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("");
    INERT_COMMANDS.contains(&name)
        && is_plain_command(command)
        && !command.contains(['*', '?', '['])
        && !tool_input.contains_key("workdir")
}

/// The grant an Always-allow tap makes for this card tool + input.
pub fn grant_for<'a>(card_tool: &'a str, tool_input: &'a Map<String, Value>) -> Grant<'a> {
    if card_tool != "shell" {
        return Grant {
            tool: card_tool,
            prefix: None,
            exact: None,
        };
    }
    let command = tool_input
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("");
    let name = command.split(' ').next().unwrap_or("");
    if name_grantable(name, tool_input) {
        Grant {
            tool: "shell",
            prefix: Some(name),
            exact: None,
        }
    } else {
        Grant {
            tool: "shell",
            prefix: None,
            exact: Some(command),
        }
    }
}

/// The card's Always-allow label for it (`permissionGrant`): `cmd:touch` · `exact` · `tool:<id>`.
pub fn grant_text(card_tool: &str, tool_input: &Map<String, Value>) -> String {
    let g = grant_for(card_tool, tool_input);
    match (g.prefix, g.exact) {
        (Some(prefix), _) => grant_entry("cmd", Some(prefix)),
        (None, Some(_)) => "exact".to_owned(),
        (None, None) => grant_entry("tool", Some(g.tool)),
    }
}

/// Does `grant` (one entry of the grants file, read leniently) cover this request? A name grant re-checks
/// that the request is still name-grantable, so an old name grant for a non-inert tool matches nothing.
pub fn grant_matches(
    grant: &Map<String, Value>,
    card_tool: &str,
    tool_input: &Map<String, Value>,
) -> bool {
    if grant.get("tool").and_then(Value::as_str) != Some(card_tool) {
        return false;
    }
    if card_tool != "shell" {
        return true;
    }
    if !only_command_keys(tool_input) {
        return false;
    }
    let command = tool_input
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(exact) = grant.get("exact").and_then(Value::as_str) {
        return command == exact;
    }
    grant
        .get("prefix")
        .and_then(Value::as_str)
        .is_some_and(|prefix| {
            name_grantable(prefix, tool_input)
                && (command == prefix
                    || command
                        .strip_prefix(prefix)
                        .is_some_and(|rest| rest.starts_with(' ')))
        })
}

/// The grants file can hold a few dozen entries; anything larger is not ours.
const GRANTS_READ_LIMIT: usize = 1024 * 1024;

/// The session's grants: the array's object entries that carry a string `tool`, each kept WHOLE (any other
/// key and its type) so a rewrite keeps them byte for byte. Unreadable → none.
pub fn read_grants(path: &Path) -> Vec<Map<String, Value>> {
    let Ok(text) = fsx::read_limited(path, GRANTS_READ_LIMIT) else {
        return Vec::new();
    };
    let mut scratch = None;
    let Some(mut root) = from_json_text::<Value>(&text, &mut scratch) else {
        return Vec::new();
    };
    // Written back by store_grant: in JavaScript property order, as `JSON.parse` held it.
    js_property_order(&mut root);
    let Value::Array(list) = root else {
        return Vec::new();
    };
    list.into_iter()
        .filter_map(|g| match g {
            Value::Object(m) if m.get("tool").is_some_and(Value::is_string) => Some(m),
            _ => None,
        })
        .collect()
}

/// Is this request covered by a stored grant of its session?
pub fn granted(sessions_dir: &Path, session_id: &SessionId, request: &PermissionStdin<'_>) -> bool {
    read_grants(&crate::session::marker::devin_grants_path(
        sessions_dir,
        session_id,
    ))
    .iter()
    .any(|g| grant_matches(g, request.tool_name, &request.tool_input))
}

/// Append one grant (deduplicated by its JSON text). ponytail: read-modify-write, so two Always-allow taps
/// in the same instant can drop one (that prompt just asks again); add a lock if that ever shows up.
///
/// # Errors
///
/// The atomic write's I/O error.
pub fn store_grant(
    sessions_dir: &Path,
    session_id: &SessionId,
    grant: &Grant<'_>,
) -> std::io::Result<()> {
    let path = crate::session::marker::devin_grants_path(sessions_dir, session_id);
    let new_text = to_js_json(grant).map_err(std::io::Error::other)?;
    let grants = read_grants(&path);
    let mut texts = Vec::with_capacity(grants.len() + 1);
    for g in &grants {
        texts.push(to_js_json(g).map_err(std::io::Error::other)?);
    }
    if texts.contains(&new_text) {
        return Ok(());
    }
    texts.push(new_text);
    let file = format!("[{}]", texts.join(","));
    fsx::atomic_write(&path, file.as_bytes(), Some(MODE_OWNER_ONLY))
}

// ── the hold's decision line → Devin's ──────────────────────────────────────────────────────────

/// `hookSpecificOutput.decision` of the hold's emitted line, when it parses.
fn decision_of(line: &str) -> Option<Map<String, Value>> {
    let root = parse_object(line)?;
    match root.get("hookSpecificOutput")?.get("decision")? {
        Value::Object(d) => Some(d.clone()),
        _ => None,
    }
}

/// Did the phone answer Always allow? Only the allow-always line carries `updatedPermissions` for Devin.
pub fn grants_always(line: Option<&str>) -> bool {
    line.and_then(decision_of).is_some_and(|d| {
        d.get("behavior").and_then(Value::as_str) == Some("allow")
            && d.get("updatedPermissions")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
    })
}

/// JavaScript's `String(v)` for a JSON value.
fn js_string(v: &Value) -> Cow<'_, str> {
    match v {
        Value::String(s) => Cow::Borrowed(s),
        Value::Null => Cow::Borrowed("null"),
        Value::Bool(b) => Cow::Borrowed(if *b { "true" } else { "false" }),
        Value::Number(n) => Cow::Owned(n.as_f64().map_or_else(|| n.to_string(), js_number_text)),
        Value::Object(_) => Cow::Borrowed("[object Object]"),
        // Array#toString: elements joined by ",", null (and undefined) as "".
        Value::Array(items) => Cow::Owned(
            items
                .iter()
                .map(|i| {
                    if i.is_null() {
                        Cow::Borrowed("")
                    } else {
                        js_string(i)
                    }
                })
                .collect::<Vec<_>>()
                .join(","),
        ),
    }
}

/// The phone's answers (Claude's `updatedInput.answers`, keyed by question text, valued by the picked
/// label(s) or typed text, plus `annotations[q].notes`) as the block reason Devin's model reads. `None` =
/// unrepresentable (the hold releases: Devin's own question card).
fn answer_reason(updated_input: Option<&Value>) -> Option<String> {
    let input = updated_input.and_then(Value::as_object)?;
    let answers: Vec<(Cow<'_, str>, &Value)> = match input.get("answers")? {
        // Parsed by parse_object: already in `Object.entries` order (array-index keys first).
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| (Cow::Borrowed(k.as_str()), v))
            .collect(),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .map(|(i, v)| (Cow::Owned(i.to_string()), v))
            .collect(),
        _ => return None,
    };
    if answers.is_empty() {
        return None;
    }
    let annotations = input.get("annotations");
    let parts: Vec<String> = answers
        .iter()
        .map(|(q, a)| {
            let note = annotations
                .and_then(|n| match n {
                    Value::Object(o) => o.get(q.as_ref()),
                    Value::Array(arr) => {
                        array_index(q).and_then(|i| arr.get(usize::try_from(i).ok()?))
                    }
                    _ => None,
                })
                .and_then(|entry| entry.get("notes"))
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty());
            match note {
                Some(note) => format!("\"{q}\" → {} (note: {note})", js_string(a)),
                None => format!("\"{q}\" → {}", js_string(a)),
            }
        })
        .collect();
    let reason = format!(
        "The user answered from their phone (Nomo): {}. Use these answers and continue; do not ask the same question again.",
        parts.join("; ")
    );
    (utf16_len(&reason) <= ANSWER_REASON_MAX).then_some(reason)
}

#[derive(Serialize)]
struct Block<'a> {
    decision: &'static str,
    reason: &'a str,
}

fn block_line(reason: &str) -> String {
    // A struct of two strings always serialises.
    to_js_json(&Block {
        decision: "block",
        reason,
    })
    .unwrap_or_default()
}

/// The hold's emitted line → Devin's decision; `""` = no opinion (print nothing). Every allow variant is an
/// approve (the Always-allow grant is stored by the caller). On a QUESTION, an answer is a block carrying it
/// (the only channel Devin's model honours), and a deny is a block saying the user declined.
pub fn decision(line: Option<&str>, is_question: bool) -> String {
    let Some(d) = line.filter(|l| !l.is_empty()).and_then(decision_of) else {
        return String::new();
    };
    let behavior = d.get("behavior").and_then(Value::as_str);
    let message = d
        .get("message")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty());
    match (is_question, behavior) {
        (true, Some("allow")) => {
            answer_reason(d.get("updatedInput")).map_or_default(|r| block_line(&r))
        }
        (true, Some("deny")) => block_line(match message {
            Some(note) if note != DENIED_FROM_PHONE => note,
            _ => QUESTION_DENIED,
        }),
        (false, Some("allow")) => APPROVE.to_owned(),
        (false, Some("deny")) => block_line(message.unwrap_or(DENIED_FROM_PHONE)),
        _ => String::new(),
    }
}

/// One Devin `PermissionRequest` (or `ask_user_question` `PreToolUse`) → Devin's decision line, or `""` for no
/// opinion (`runDevinApproval`). `root` is the plugin root Nomo's own skill commands are rebuilt under;
/// `abandoned` says Devin gave up on the hook (it SIGKILLs our parent shell: our parent pid changes).
/// Never fails.
pub fn run_approval(
    hook_env: &HookEnv,
    lookup: &dyn Fn(&str) -> Option<String>,
    raw: &str,
    root: &str,
    abandoned: &mut dyn FnMut() -> bool,
    hold_deadline_ms: f64,
) -> String {
    let Some(project_dir) = lookup("DEVIN_PROJECT_DIR") else {
        return String::new();
    };
    let mut scratch = None;
    let Some(input) = DevinInput::parse(raw, &mut scratch) else {
        return String::new();
    };
    let Some(request) = permission_stdin(&input, Some(project_dir.as_str())) else {
        return String::new();
    };
    let Ok(stdin) = request.to_json() else {
        return String::new();
    };
    let Some(session) = SessionId::parse(request.session_id) else {
        return String::new();
    };
    // Nothing below auto-approves on an unpaired computer: Devin's own prompt decides. A grants file a
    // crashed session left behind must not outlive the pairing.
    let paired = load_config(&hook_env.paths).is_some();
    // Nomo's OWN safe skill commands never become a phone card: only byte for byte the skill's command.
    if paired && is_own_exec(&request, root) {
        return APPROVE.to_owned();
    }
    // An Always-allow grant answers at once (before the pause gate and any card), except for anything
    // that pairs, unpairs, resets, uninstalls or touches Nomo's state: that always asks.
    let sessions_dir = hook_env.paths.sessions_dir();
    if paired
        && !request.is_question()
        && !request_touches_lifecycle(&request)
        && granted(&sessions_dir, &session, &request)
    {
        return APPROVE.to_owned();
    }
    let mut line: Option<String> = None;
    let mut emit = |l: String| line = Some(l);
    // Paused approvals: the status producer posts the yellow heads-up, from this process.
    let mut delegate = || super::hook::run_hook(hook_env, &lookup, raw, &mut std::io::sink());
    let env = HoldEnv {
        paths: hook_env.paths.clone(),
        seams: hook_env.seams.clone(),
        env: lookup,
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a millisecond budget below a day, from a whole-number seam"
    )]
    let deadline_at = UnixMillis(env.seams.clock.now().0 + hold_deadline_ms as i64);
    run_hold(
        &mut HoldCall {
            agent: Agent::Devin,
            stdin: Stdin::Given(stdin),
            delegate: &mut delegate,
            emit: &mut emit,
            deadline_at: Some(deadline_at),
            abandoned: Some(abandoned),
            stop: None,
            grant: Some(grant_text(request.tool_name, &request.tool_input)),
            detail: None,
            card_extra: None,
            exact: None,
            hold_id: None,
            request_id: None,
            on_granted: None,
        },
        &env,
    );
    trace_exit_event(&env.paths, env.seams.clock, 0);
    let is_question = request.is_question();
    if !is_question && grants_always(line.as_deref()) {
        // Best effort: no grant just means the next request asks again.
        let _ = store_grant(
            &sessions_dir,
            &session,
            &grant_for(request.tool_name, &request.tool_input),
        );
    }
    decision(line.as_deref(), is_question)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::json;

    /// The phone's answer is turned into text by `String(v)`, which walks nested arrays: one as deep as a parse
    /// allows (a wrapping object, `updatedInput`, `answers`, then 509 arrays) is written out on the smallest stack.
    #[test]
    fn an_answer_nested_to_the_depth_limit_is_written_on_a_small_stack() {
        use crate::base::json::{MAX_DEPTH, deep};
        let reason = deep::on_small_stack(|| {
            let input = deep::value(&format!(
                r#"{{"answers":{{"q":{}}}}}"#,
                deep::arrays(MAX_DEPTH - 3)
            ));
            answer_reason(Some(&input))
        });
        assert!(reason.unwrap().contains("\"q\" → 1."));
    }

    #[test]
    fn the_lifecycle_patterns_compile() {
        assert_eq!(LIFECYCLE.len(), 7);
    }

    #[test]
    fn devin_approval_vectors() {
        for r in rows("m5-devin-approval.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let got = match str_at(&r, "/input/kind") {
                "stdin" => {
                    let text = i["raw"]
                        .as_str()
                        .map_or_else(|| i["input"].to_string(), str::to_owned);
                    let mut scratch = None;
                    let input = DevinInput::parse(&text, &mut scratch).unwrap();
                    json!(permission_stdin(&input, i["cwd"].as_str()).map(|s| s.to_json().unwrap()))
                }
                "lifecycle" => json!(is_nomo_lifecycle_command(str_at(&r, "/input/command"))),
                "skill" => json!(is_skill_command(
                    str_at(&r, "/input/command"),
                    str_at(&r, "/input/root")
                )),
                "grant" => {
                    let input = i["input"].as_object().unwrap();
                    let tool = str_at(&r, "/input/tool");
                    json!({"grant": serde_json::to_value(grant_for(tool, input)).unwrap(), "text": grant_text(tool, input)})
                }
                "matches" => json!(grant_matches(
                    i["grant"].as_object().unwrap(),
                    str_at(&r, "/input/tool"),
                    i["input"].as_object().unwrap()
                )),
                "decision" => json!(decision(
                    i["line"].as_str(),
                    i["isQuestion"].as_bool().unwrap()
                )),
                other => panic!("unhandled row kind {other}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    #[cfg(unix)] // Windows: asserts Unix file modes
    #[test]
    fn grants_are_stored_once_and_keep_foreign_entries() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::base::fsx::testdir::TestDir::new("devingrants");
        let d = dir.path();
        let id = SessionId::parse("brawny-shirt").unwrap();
        let path = crate::session::marker::devin_grants_path(d, &id);
        std::fs::write(
            &path,
            r#"[{"tool":"Write","x":1.0,"10":1,"1":2},5,{"no":"tool"}]"#,
        )
        .unwrap();
        let input = json!({"command": "touch a"});
        let g = grant_for("shell", input.as_object().unwrap());
        store_grant(d, &id, &g).unwrap();
        store_grant(d, &id, &g).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"[{"1":2,"10":1,"tool":"Write","x":1},{"tool":"shell","prefix":"touch"}]"#
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let text = r#"{"hook_event_name":"PermissionRequest","session_id":"brawny-shirt","tool_name":"exec","tool_input":{"command":"touch b"}}"#;
        let mut scratch = None;
        let devin = DevinInput::parse(text, &mut scratch).unwrap();
        let request = permission_stdin(&devin, None).unwrap();
        assert!(granted(d, &id, &request));
        assert!(grants_always(Some(
            r#"{"hookSpecificOutput":{"decision":{"behavior":"allow","updatedPermissions":[{}]}}}"#
        )));
        assert!(!grants_always(Some(
            r#"{"hookSpecificOutput":{"decision":{"behavior":"allow"}}}"#
        )));
    }

    #[test]
    fn ledger_agent_devin_approval_vectors() {
        for r in rows("ledger-agent-devin-approval.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let (func, _) = name.split_once('/').unwrap();
            let got = match func {
                "devinPermissionStdin" => {
                    let text = i["input"].to_string();
                    let mut scratch = None;
                    let input = DevinInput::parse(&text, &mut scratch).unwrap();
                    json!(permission_stdin(&input, i["cwd"].as_str()).map(|s| s.to_json().unwrap()))
                }
                "devinDecision" => json!(decision(
                    i["line"].as_str(),
                    i["isQuestion"].as_bool().unwrap()
                )),
                "devinGrantFor" => {
                    let input = i["toolInput"].as_object().unwrap();
                    let tool = str_at(i, "/cardTool");
                    json!({"grant": serde_json::to_value(grant_for(tool, input)).unwrap(), "text": grant_text(tool, input)})
                }
                "devinGrantMatches" => json!(grant_matches(
                    i["grant"].as_object().unwrap(),
                    str_at(i, "/cardTool"),
                    i["toolInput"].as_object().unwrap()
                )),
                "isDevinSkillCommand" => {
                    json!(is_skill_command(str_at(i, "/command"), str_at(i, "/root")))
                }
                "isNomoLifecycleCommand" => json!(is_nomo_lifecycle_command(i.as_str().unwrap())),
                other => panic!("unhandled function {other}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    /// NOM-337: the plugin's own /nomo:usage lines, as shipped. `status` and `on` only read state or restore
    /// the default, so they run with no phone card; `off` still asks.
    #[test]
    fn the_usage_skill_status_and_on_lines_are_nomos_own() {
        let skill = include_str!("../../../../plugin/devin-skills/usage/SKILL.md");
        let lines: Vec<&str> = skill
            .lines()
            .filter(|l| l.starts_with("/bin/sh -c '"))
            .collect();
        assert_eq!(lines.len(), 3, "on, off, status");
        let safe = |arg: &str| {
            let line = lines
                .iter()
                .find(|l| l.contains(&format!("usage.mjs\" {arg};")))
                .copied()
                .unwrap_or_default();
            is_skill_command(line, "/unused")
        };
        assert!(safe("status") && safe("on"));
        assert!(!safe("off"), "turning usage off still asks the phone");
    }
}
