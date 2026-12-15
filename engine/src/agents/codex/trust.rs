//! Codex's hook trust, read only: does Codex run Nomo's hooks, or has it paused them until the user
//! re-trusts them in `/hooks` (NOM-290)? New in the Rust engine; no TypeScript original.
//!
//! Codex (0.167+) checks, before every plugin hook, that the hook's `[hooks.state."<key>"]` entry in
//! `config.toml` carries `trusted_hash == <declaration hash>` and `trusted_content_hash == <hash of the
//! whole plugin folder>`. Every Nomo update changes the folder, so every update pauses every Nomo hook
//! until the user picks Trust; until then the outage is silent (rows still appear through discovery).
//!
//! This is a FAITHFUL PORT of Codex's own check, pinned to `openai/codex` at `fcff6f63` (tag
//! `rust-v0.173.0`; `plugin_fingerprint.rs`, `plugin_trust.rs` and `config/src/hook_config.rs` are
//! byte-identical on `main` at `d67d903b`, 3 Dec 2026):
//! - `plugin_content_hash` (`hooks/src/engine/plugin_fingerprint.rs`),
//! - `PluginHookTrust::matches_hash` (`hooks/src/engine/plugin_trust.rs`),
//! - `hook_hash` + `normalize_command_hook` + `matcher_pattern_for_event` (`hooks/src/engine/discovery.rs`,
//!   `hooks/src/events/common.rs`) over `version_for_toml` (`config/src/fingerprint.rs`),
//! - `hook_key` / `plugin_hook_key_source` (`hooks/src/lib.rs`, `hooks/src/declarations.rs`),
//! - `active_plugin_version` (`core-plugin-common/src/installed.rs`).
//!
//! NEVER A FALSE ALARM: Nomo never writes trust and never asks the user for it unless it is sure. Anything
//! it cannot read exactly as Codex does (Codex absent, the config unreadable or in a shape this reader does
//! not know, a hook state key or hash scheme it does not recognise, a handler field it does not port, an
//! approval from before content hashes) is [`CodexHooks::Unknown`], and `Unknown` shows nothing on the
//! phone. Only Nomo's own Codex plugin, `nomo@nomo`, counts: the Claude plugin's stale `nomo-cc@nomo`
//! entries (registered in Codex by mistake on some Macs) are never read.
//!
//! COST: [`check`] hashes the whole plugin folder (binaries included, ~20 MB): never on a hook. The helper
//! asks through [`TrustWatch`], which re-hashes only when a cheap signal changes, plus a slow safety check.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read as _};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::agents::codex::rollout::CONFIG_TOML_READ_LIMIT;
use crate::base::clock::UnixMillis;
use crate::base::fsx;
use crate::crypto::hex;

/// Nomo's Codex plugin id (`<plugin>@<marketplace>`): the only plugin this check reads.
pub const PLUGIN_ID: &str = "nomo@nomo";
const MARKETPLACE: &str = "nomo";
const PLUGIN_NAME: &str = "nomo";
/// Codex's `DEFAULT_PLUGIN_VERSION`: a `local` version folder always wins.
const LOCAL_VERSION: &str = "local";
/// Our own manifest and hooks file are a few KB; anything near this is not ours.
const PLUGIN_JSON_READ_LIMIT: usize = 1024 * 1024;
/// The safety re-check: a change no signal sees (a file edited in place under an unchanged folder) is
/// still found within this long. Codex installs replace the version folder whole, which the signals see.
pub const TRUST_RECHECK_MS: i64 = 10 * 60_000;

/// What Codex does with Nomo's hooks right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexHooks {
    /// Every enabled Nomo hook passes Codex's check.
    Trusted,
    /// Nomo's hooks were trusted before, and Codex now holds them for review (the plugin folder changed,
    /// or a newly declared hook has never been trusted).
    NeedsRetrust,
    /// Nomo's hooks are declared but none was ever trusted.
    Untrusted,
    /// Nomo cannot tell exactly (see the module header). Shows nothing.
    Unknown,
}

impl CodexHooks {
    /// The wire word (`x-cc-codex-hooks` on the presence POST).
    pub const fn as_str(self) -> &'static str {
        match self {
            CodexHooks::Trusted => "trusted",
            CodexHooks::NeedsRetrust => "needs-retrust",
            CodexHooks::Untrusted => "untrusted",
            CodexHooks::Unknown => "unknown",
        }
    }
}

/// Codex's `plugin_content_hash`: SHA-256 over `codex-plugin-bundle-v1`, then a depth-first walk in byte
/// order of entry names. Each entry adds `u64le(len(relative path)) ‖ relative path` (the root's is empty),
/// then `directory`, or `file ‖ u64le(size) ‖ bytes`. `__pycache__`, `.venv`, `*.pyc` and `*.egg-info` are
/// skipped with their whole subtree. Anything else (a symlink, a socket) is an error: Codex then refuses to
/// run the plugin's hooks at all, which no Trust fixes.
///
/// # Errors
///
/// The root is not a directory, an entry is neither a directory nor a regular file, a file changed size
/// while it was read, or any read failed.
pub fn plugin_content_hash(root: &Path) -> io::Result<String> {
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(io::Error::other("plugin root is not a directory"));
    }
    let mut pending = vec![root.to_path_buf()];
    let mut hash = Sha256::new();
    hash.update(b"codex-plugin-bundle-v1");
    let mut buffer = vec![0_u8; 64 * 1024];
    while let Some(path) = pending.pop() {
        let relative = path.strip_prefix(root).map_err(io::Error::other)?;
        if relative
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(is_skipped_name)
        {
            continue;
        }
        let name = relative.as_os_str().as_encoded_bytes();
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            hash.update(b"directory");
            let mut entries = fs::read_dir(&path)?.collect::<io::Result<Vec<_>>>()?;
            entries.sort_by_key(fs::DirEntry::file_name);
            pending.extend(entries.iter().rev().map(fs::DirEntry::path));
        } else if metadata.is_file() {
            hash.update(b"file");
            let length = metadata.len();
            hash.update(length.to_le_bytes());
            // Bounded to the observed size, so a file growing under us is caught, as Codex does.
            let mut file = fs::File::open(&path)?.take(length.saturating_add(1));
            let mut bytes_read = 0_u64;
            loop {
                let count = file.read(&mut buffer)?;
                let Some(chunk) = buffer.get(..count).filter(|c| !c.is_empty()) else {
                    break;
                };
                bytes_read += count as u64;
                hash.update(chunk);
            }
            if bytes_read != length {
                return Err(io::Error::other("plugin file changed while fingerprinting"));
            }
        } else {
            return Err(io::Error::other("unsupported plugin entry type"));
        }
    }
    Ok(format!("sha256:{}", hex(&hash.finalize())))
}

#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "Codex's skip list is case-sensitive (`ends_with`); folding case would hash a different set"
)]
fn is_skipped_name(name: &str) -> bool {
    matches!(name, "__pycache__" | ".venv") || name.ends_with(".pyc") || name.ends_with(".egg-info")
}

/// Codex's `hook_event_key_label`, from the hooks file's event name.
fn event_label(event: &str) -> Option<&'static str> {
    Some(match event {
        "PreModelRequest" => "pre_model_request",
        "PostModelRequest" => "post_model_request",
        "PreToolUse" => "pre_tool_use",
        "PermissionRequest" => "permission_request",
        "PostToolUse" => "post_tool_use",
        "PreCompact" => "pre_compact",
        "PostCompact" => "post_compact",
        "SessionStart" => "session_start",
        "SessionEnd" => "session_end",
        "UserPromptSubmit" => "user_prompt_submit",
        "SubagentStart" => "subagent_start",
        "SubagentStop" => "subagent_stop",
        "Stop" => "stop",
        "Interrupt" => "interrupt",
        _ => return None,
    })
}

fn is_event_label(label: &str) -> bool {
    matches!(
        label,
        "pre_model_request"
            | "post_model_request"
            | "pre_tool_use"
            | "permission_request"
            | "post_tool_use"
            | "pre_compact"
            | "post_compact"
            | "session_start"
            | "session_end"
            | "user_prompt_submit"
            | "subagent_start"
            | "subagent_stop"
            | "stop"
            | "interrupt"
    )
}

/// The plugin's `hooks.json` as Codex reads it (`HooksFile`, `deny_unknown_fields`). Groups and handlers
/// are stricter than Codex on purpose: a key this port does not hash (`onFailure`, `additionalContextLimit`,
/// an MCP handler) must not be silently dropped from the declaration hash, so it fails the parse → Unknown.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HooksFile {
    #[serde(default, rename = "description")]
    _description: Option<String>,
    hooks: BTreeMap<String, Vec<MatcherGroup>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MatcherGroup {
    #[serde(default)]
    matcher: Option<String>,
    #[serde(default)]
    hooks: Vec<CommandHandler>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandHandler {
    #[serde(rename = "type")]
    kind: String,
    command: String,
    /// Dropped on macOS/Linux, as Codex does outside Windows.
    #[serde(default, rename = "commandWindows")]
    _command_windows: Option<String>,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default, rename = "async")]
    run_async: bool,
    #[serde(default, rename = "statusMessage")]
    status_message: Option<String>,
}

/// `NormalizedHookIdentity` as `version_for_toml` sees it: TOML drops every `None`, then the JSON is
/// written with sorted keys and no spaces. Field order here IS that sorted order.
#[derive(Serialize)]
struct Identity<'a> {
    event_name: &'a str,
    hooks: [IdentityHandler<'a>; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    matcher: Option<&'a str>,
}

#[derive(Serialize)]
struct IdentityHandler<'a> {
    #[serde(rename = "async")]
    run_async: bool,
    command: &'a str,
    #[serde(rename = "statusMessage", skip_serializing_if = "Option::is_none")]
    status_message: Option<&'a str>,
    timeout: u64,
    #[serde(rename = "type")]
    kind: &'static str,
}

/// Codex's `hook_hash` for one command handler, or `None` for a handler Codex would skip (an empty
/// command) or that this port does not cover (not `command`).
fn declaration_hash(
    label: &str,
    matcher: Option<&str>,
    handler: &CommandHandler,
) -> Option<String> {
    if handler.kind != "command" || handler.command.trim().is_empty() {
        return None;
    }
    // `normalize_command_hook`: SessionEnd and Interrupt default to 1 s, capped at 3 s; others 600 s.
    let timeout = match label {
        "session_end" | "interrupt" => handler.timeout.unwrap_or(1).clamp(1, 3),
        _ => handler.timeout.unwrap_or(600).max(1),
    };
    // `matcher_pattern_for_event`: these events ignore a matcher.
    let matcher = match label {
        "pre_model_request" | "post_model_request" | "user_prompt_submit" | "stop"
        | "interrupt" => None,
        _ => matcher,
    };
    let identity = Identity {
        event_name: label,
        hooks: [IdentityHandler {
            run_async: handler.run_async,
            command: &handler.command,
            status_message: handler.status_message.as_deref(),
            timeout,
            kind: "command",
        }],
        matcher,
    };
    let json = serde_json::to_vec(&identity).ok()?;
    Some(format!("sha256:{}", hex(&Sha256::digest(&json))))
}

/// One hook the active plugin declares: its `[hooks.state]` key and its declaration hash.
#[derive(Debug, PartialEq, Eq)]
struct Declared {
    key: String,
    declaration_hash: String,
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(default)]
    hooks: Option<String>,
}

/// Every hook the plugin at `root` declares, keyed as Codex keys them; `None` when any part is not exactly
/// what this port reads (the manifest's `hooks` not a plain relative path, the file in another shape).
fn declared_hooks(root: &Path) -> Option<Vec<Declared>> {
    let manifest = fsx::read_limited(
        &root.join(".codex-plugin/plugin.json"),
        PLUGIN_JSON_READ_LIMIT,
    )
    .ok()?;
    let manifest: Manifest = serde_json::from_str(&manifest).ok()?;
    let declared = manifest.hooks?;
    let relative = declared.strip_prefix("./").unwrap_or(&declared);
    let plain = !relative.is_empty()
        && Path::new(relative)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
    if !plain {
        return None;
    }
    let text = fsx::read_limited(&root.join(relative), PLUGIN_JSON_READ_LIMIT).ok()?;
    let file: HooksFile = serde_json::from_str(&text).ok()?;
    let mut out = Vec::new();
    for (event, groups) in &file.hooks {
        let label = event_label(event)?;
        for (group_index, group) in groups.iter().enumerate() {
            for (handler_index, handler) in group.hooks.iter().enumerate() {
                out.push(Declared {
                    key: format!("{PLUGIN_ID}:{relative}:{label}:{group_index}:{handler_index}"),
                    declaration_hash: declaration_hash(label, group.matcher.as_deref(), handler)?,
                });
            }
        }
    }
    Some(out)
}

/// `active_plugin_version` + `plugin_root`: `<codex home>/plugins/cache/nomo/nomo/<version>`, the version
/// being `local` when present, else the highest. Only real folders count (`DirEntry::file_type`, so the
/// `2.5.4 -> 2.5.5` link an update leaves is not a version). `None` when two candidates are not both plain
/// `X.Y.Z` (Codex's semver order on pre-releases and build tags is not ported: unknown, not a guess).
fn active_plugin_root(codex_home: &Path) -> Option<PathBuf> {
    let base = codex_home
        .join("plugins/cache")
        .join(MARKETPLACE)
        .join(PLUGIN_NAME);
    let versions: Vec<String> = fs::read_dir(&base)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|v| is_version_segment(v))
        .collect();
    let chosen = if versions.iter().any(|v| v == LOCAL_VERSION) {
        LOCAL_VERSION
    } else if let [only] = versions.as_slice() {
        only.as_str()
    } else {
        let mut plain = Vec::with_capacity(versions.len());
        for v in &versions {
            plain.push((plain_version(v)?, v.as_str()));
        }
        plain.into_iter().max_by_key(|(n, _)| *n)?.1
    };
    Some(base.join(chosen))
}

/// `validate_plugin_version_segment`.
fn is_version_segment(v: &str) -> bool {
    !v.is_empty()
        && v != "."
        && v != ".."
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

/// A semver core `X.Y.Z` (no leading zeros, nothing after), as numbers.
fn plain_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.split('.').map(|p| {
        let leading_zero = p.len() > 1 && p.starts_with('0');
        (!p.is_empty() && !leading_zero && p.bytes().all(|b| b.is_ascii_digit()))
            .then(|| p.parse::<u64>().ok())
            .flatten()
    });
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// One `[hooks.state."<key>"]` entry (Codex's `HookStateToml`).
#[derive(Debug, Default, PartialEq, Eq)]
struct HookState {
    enabled: Option<bool>,
    trusted_hash: Option<String>,
    trusted_content_hash: Option<String>,
}

/// What `config.toml` says about Nomo's plugin and its hooks.
#[derive(Debug, Default, PartialEq, Eq)]
struct CodexConfig {
    /// `[plugins."nomo@nomo"] enabled`.
    plugin_enabled: Option<bool>,
    /// Every `[hooks.state."nomo@nomo:…"]` entry, by key.
    states: HashMap<String, HookState>,
}

/// Which table the line scan is in.
enum Table {
    Other,
    Plugin,
    State(String),
}

/// A reader for the part of `config.toml` this check needs, as Codex writes it (`toml_edit`: one
/// `[hooks.state."<key>"]` table per hook, one-line values). `None` (→ Unknown) the moment anything that
/// could carry Nomo's trust is in a form it does not read: an inline or dotted table, a sub-table, a
/// repeated table or key, a quoted key name, a value that is not a one-line string or boolean, a key
/// shape other than `nomo@nomo:<file>:<event>:<n>:<n>`, or a hash that is not `sha256:` + 64 hex digits.
fn parse_config(toml: &str) -> Option<CodexConfig> {
    let mut config = CodexConfig::default();
    let mut table = Table::Other;
    let mut plugin_seen = false;
    let mut in_multiline = false;
    for raw in toml.lines() {
        // A header-looking line inside a multi-line string is text, not a table.
        let quotes = raw.matches("\"\"\"").count() + raw.matches("'''").count();
        let was_multiline = in_multiline;
        in_multiline ^= quotes % 2 == 1;
        if was_multiline || quotes > 0 {
            if raw.contains(PLUGIN_ID) {
                return None;
            }
            continue;
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            table = match table_path(line) {
                Some(path) => match path.as_slice() {
                    [p, id] if p == "plugins" && id == PLUGIN_ID => {
                        if std::mem::replace(&mut plugin_seen, true) {
                            return None;
                        }
                        Table::Plugin
                    }
                    [h, s, key, rest @ ..] if h == "hooks" && s == "state" && is_ours(key) => {
                        if !rest.is_empty() || !is_state_key(key) || config.states.contains_key(key)
                        {
                            return None;
                        }
                        config.states.insert(key.to_owned(), HookState::default());
                        Table::State(key.to_owned())
                    }
                    [p, id, ..] if p == "plugins" && id == PLUGIN_ID => return None,
                    _ => Table::Other,
                },
                None if line.contains(PLUGIN_ID) || line.contains("hooks") => return None,
                None => Table::Other,
            };
            continue;
        }
        let Some((key, value)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) else {
            if line.contains(PLUGIN_ID) {
                return None;
            }
            continue;
        };
        match &table {
            Table::Other => {
                // Nomo's trust spelled any other way (`state = { … }`, a dotted root key).
                if line.contains(PLUGIN_ID) {
                    return None;
                }
            }
            Table::Plugin => {
                if key == "enabled" {
                    if config.plugin_enabled.is_some() {
                        return None;
                    }
                    config.plugin_enabled = Some(toml_bool(value)?);
                } else if !is_bare_key(key) {
                    return None;
                }
            }
            Table::State(state_key) => {
                let state = config.states.get_mut(state_key)?;
                match key {
                    "enabled" => {
                        if state.enabled.replace(toml_bool(value)?).is_some() {
                            return None;
                        }
                    }
                    "trusted_hash" => {
                        let hash = sha256_value(value)?;
                        if state.trusted_hash.replace(hash).is_some() {
                            return None;
                        }
                    }
                    "trusted_content_hash" => {
                        let hash = sha256_value(value)?;
                        if state.trusted_content_hash.replace(hash).is_some() {
                            return None;
                        }
                    }
                    // A field Codex added later: ignored, as Codex's own older readers ignore it. A
                    // quoted or dotted key could be one of ours spelled another way.
                    other if is_bare_key(other) => {}
                    _ => return None,
                }
            }
        }
    }
    Some(config)
}

fn is_ours(key: &str) -> bool {
    key.strip_prefix(PLUGIN_ID)
        .is_some_and(|rest| rest.starts_with(':'))
}

/// `hook_key`: `nomo@nomo:<relative hooks file>:<event label>:<group>:<handler>`.
fn is_state_key(key: &str) -> bool {
    let mut parts = key.rsplitn(4, ':');
    let (Some(handler), Some(group), Some(label), Some(head)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let index = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    index(handler)
        && index(group)
        && is_event_label(label)
        && head
            .strip_prefix(PLUGIN_ID)
            .and_then(|r| r.strip_prefix(':'))
            .is_some_and(|file| !file.is_empty())
}

fn is_bare_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// A table header's dotted path: bare keys and one-line quoted keys (`"…"` with JSON-compatible escapes,
/// `'…'` literal). `None` for an array of tables or anything else.
fn table_path(line: &str) -> Option<Vec<String>> {
    if line.starts_with("[[") {
        return None;
    }
    let mut rest = line.strip_prefix('[')?.trim_start();
    let mut path = Vec::new();
    loop {
        let (segment, after) = if let Some(quoted) = rest.strip_prefix('"') {
            let end = closing_quote(quoted)?;
            let body = quoted.get(..end)?;
            let decoded: String = serde_json::from_str(&format!("\"{body}\"")).ok()?;
            (decoded, quoted.get(end + 1..)?)
        } else if let Some(quoted) = rest.strip_prefix('\'') {
            let end = quoted.find('\'')?;
            (quoted.get(..end)?.to_owned(), quoted.get(end + 1..)?)
        } else {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                .unwrap_or(rest.len());
            let bare = rest.get(..end)?;
            if bare.is_empty() {
                return None;
            }
            (bare.to_owned(), rest.get(end..)?)
        };
        path.push(segment);
        let after = after.trim_start();
        if let Some(next) = after.strip_prefix('.') {
            rest = next.trim_start();
            continue;
        }
        let tail = after.strip_prefix(']')?.trim();
        return (tail.is_empty() || tail.starts_with('#')).then_some(path);
    }
}

/// The byte index of the closing `"` of a basic string body (skipping `\"`).
fn closing_quote(body: &str) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        match c {
            '\\' if !escaped => escaped = true,
            '"' if !escaped => return Some(i),
            _ => escaped = false,
        }
    }
    None
}

/// A value with an optional trailing comment removed (only after a closed value).
fn value_then_comment(value: &str, len: usize) -> Option<&str> {
    let (head, tail) = (value.get(..len)?, value.get(len..)?.trim());
    (tail.is_empty() || tail.starts_with('#')).then_some(head)
}

fn toml_bool(value: &str) -> Option<bool> {
    for (word, b) in [("true", true), ("false", false)] {
        if value.starts_with(word) {
            value_then_comment(value, word.len())?;
            return Some(b);
        }
    }
    None
}

/// A one-line string holding `sha256:` + 64 lowercase hex digits (the only scheme Codex writes today).
fn sha256_value(value: &str) -> Option<String> {
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let body = value.get(1..)?;
    let end = body.find(quote)?;
    value_then_comment(value, end + 2)?;
    let text = body.get(..end)?;
    let digest = text.strip_prefix("sha256:")?;
    (digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    .then(|| text.to_owned())
}

/// Codex's trust verdict on Nomo's hooks, read from `<codex_home>/config.toml` and the active plugin folder.
/// Blocking, and hashes the whole folder when Nomo's hooks have trust entries: call it from the helper's
/// blocking pool through [`TrustWatch`], or from a command, never from a hook.
pub fn check(codex_home: &Path) -> CodexHooks {
    check_inner(codex_home).unwrap_or(CodexHooks::Unknown)
}

fn check_inner(codex_home: &Path) -> Option<CodexHooks> {
    let toml = fsx::read_limited_following(&codex_home.join("config.toml"), CONFIG_TOML_READ_LIMIT)
        .ok()?;
    let config = parse_config(&toml)?;
    // Disabled (or never enabled) is not a trust question.
    if config.plugin_enabled != Some(true) {
        return None;
    }
    let root = active_plugin_root(codex_home)?;
    let declared = declared_hooks(&root)?;
    let mut content_hash: Option<String> = None;
    let (mut trusted, mut modified, mut untrusted) = (0_usize, 0_usize, 0_usize);
    for hook in &declared {
        let state = config.states.get(&hook.key);
        // `hook_enabled`: a hook the user switched off never runs, trusted or not.
        if state.and_then(|s| s.enabled) == Some(false) {
            continue;
        }
        let Some(trusted_hash) = state.and_then(|s| s.trusted_hash.as_deref()) else {
            untrusted += 1;
            continue;
        };
        // A pre-content-hash approval goes through Codex's one-time legacy migration (a baseline file
        // under `.hook-trust/`), which this port does not read. Not ported: unknown.
        let expected = state.and_then(|s| s.trusted_content_hash.as_deref())?;
        if content_hash.is_none() {
            content_hash = Some(plugin_content_hash(&root).ok()?);
        }
        if content_hash.as_deref() != Some(expected) {
            modified += 1;
        } else if trusted_hash != hook.declaration_hash {
            // Same folder, other declaration hash: Codex changed its recipe (a real re-trust) OR this
            // port drifted from Codex (a false alarm). Indistinguishable from here, so unknown.
            return None;
        } else {
            trusted += 1;
        }
    }
    Some(match (trusted, modified, untrusted) {
        (0, 0, 0) => return None,
        (_, 0, 0) => CodexHooks::Trusted,
        (0, 0, _) => CodexHooks::Untrusted,
        _ => CodexHooks::NeedsRetrust,
    })
}

/// What a re-hash would see differently, read with a few `stat`s: `config.toml` (followed, as Codex
/// reads it) and the active version folder. An update replaces the folder (new inode); a Trust rewrites
/// the config.
#[derive(Debug, PartialEq, Eq)]
struct Signals {
    config: Option<Stamp>,
    root: Option<(PathBuf, Stamp)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i64,
    mtime_nsec: i64,
}

impl Stamp {
    #[cfg(unix)]
    #[expect(
        clippy::unnecessary_wraps,
        reason = "`None` on Windows (below); always a stamp here"
    )]
    fn of(meta: &fs::Metadata) -> Option<Self> {
        Some(Stamp {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mtime: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
        })
    }

    /// Windows: no stamp (std has no stable file index there), so only the slow re-check runs. Codex hooks are
    /// not on Windows yet anyway (after 2.5.8).
    #[cfg(windows)]
    fn of(_meta: &fs::Metadata) -> Option<Self> {
        None
    }
}

impl Signals {
    fn read(codex_home: &Path) -> Self {
        let root = active_plugin_root(codex_home).and_then(|root| {
            let stamp = Stamp::of(&fs::symlink_metadata(&root).ok()?)?;
            Some((root, stamp))
        });
        Signals {
            config: fs::metadata(codex_home.join("config.toml"))
                .ok()
                .and_then(|m| Stamp::of(&m)),
            root,
        }
    }
}

/// The helper's cached [`check`]: one verdict, re-computed only when [`Signals`] change or
/// [`TRUST_RECHECK_MS`] passed. BOUND: one entry.
#[derive(Debug, Default)]
pub struct TrustWatch {
    codex_home: PathBuf,
    last: Option<(Signals, CodexHooks, UnixMillis)>,
}

impl TrustWatch {
    pub fn new(codex_home: PathBuf) -> Self {
        TrustWatch {
            codex_home,
            last: None,
        }
    }

    /// The verdict now. Blocking (a few `stat`s; the full hash only when something changed).
    pub fn current(&mut self, now: UnixMillis) -> CodexHooks {
        let signals = Signals::read(&self.codex_home);
        if let Some((seen, verdict, at)) = &self.last
            && *seen == signals
            && now.0.saturating_sub(at.0) < TRUST_RECHECK_MS
        {
            return *verdict;
        }
        let verdict = check(&self.codex_home);
        self.last = Some((signals, verdict, now));
        verdict
    }
}

#[cfg(test)]
// Unix only for now: Codex hooks are not on Windows yet, not built on Windows yet.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::fmt::Write as _;

    // Golden vectors from Codex ITSELF: `codex app-server` (codex-cli 0.173.0) `hooks/list` in a scratch
    // CODEX_HOME holding these exact trees; its `currentHash` is `<declaration>/<content>`. Codex refused
    // the symlink tree ("failed to fingerprint plugin contents: unsupported plugin entry type").
    const GOLD_MANIFEST: &str =
        r#"{"name": "gold", "version": "1.0.0", "hooks": "./hooks/hooks.json"}"#;
    const GOLD_HOOKS: &str = r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "true", "timeout": 5}]}], "PreToolUse": [{"matcher": "*", "hooks": [{"type": "command", "command": "echo hi", "statusMessage": "s"}]}]}}"#;
    const GOLD_DECL_PRE_TOOL_USE: &str =
        "sha256:e674eaa1694fc46b54f8dd267b63a2a0a0d3be2be3187758b5887714a31539d2";
    const GOLD_DECL_STOP: &str =
        "sha256:99551a51b888f6dc725f1199663b7b1e1ef9bb9b9cab0612d84e5e9218aca6f5";
    const GOLD_MINIMAL: &str =
        "sha256:0899b0ed422d83a1c2890f8de8fb3afd26e34a42c0b7423eed689f0cc65ad723";
    const GOLD_NESTED: &str =
        "sha256:f86617c68699fefdadd8cb477d4857616174e3fb6b78f5d14867ac3181d979c7";
    const GOLD_SKIPS: &str =
        "sha256:7f908ae0115deec8cc1659ce8be554442af717332cab55b8140d53272d5861a8";

    fn write(root: &Path, rel: &str, bytes: &[u8]) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn gold_tree(root: &Path, kind: &str) {
        write(root, ".codex-plugin/plugin.json", GOLD_MANIFEST.as_bytes());
        write(root, "hooks/hooks.json", GOLD_HOOKS.as_bytes());
        match kind {
            "nested" => {
                write(root, "a/b/c.txt", b"deep\n");
                let bytes: Vec<u8> = (0..=255_u8).cycle().take(256 * 3).collect();
                write(root, "a/z.bin", &bytes);
                fs::create_dir_all(root.join("empty-dir")).unwrap();
                write(root, "B upper", b"");
                write(root, "odd name ✓ é.txt", b"unicode name");
                write(root, "x\ny", b"newline in name");
            }
            "skips" => {
                write(root, "__pycache__/m.cpython-312.pyc", b"x");
                write(root, "pkg/mod.pyc", b"x");
                write(root, "pkg/mod.py", b"print(1)\n");
                write(root, ".venv/bin/python", b"x");
                write(root, "pkg.egg-info/PKG-INFO", b"x");
            }
            _ => {}
        }
    }

    #[test]
    fn the_content_hash_matches_codex_byte_for_byte() {
        for (kind, expected) in [
            ("minimal", GOLD_MINIMAL),
            ("nested", GOLD_NESTED),
            ("skips", GOLD_SKIPS),
        ] {
            let dir = TestDir::new("codex-trust");
            let root = dir.path().join("1.0.0");
            gold_tree(&root, kind);
            assert_eq!(plugin_content_hash(&root).unwrap(), expected, "{kind}");
        }
        // Hand-computed: an empty root is the marker, u64le(0), "", "directory".
        let dir = TestDir::new("codex-trust");
        let empty = dir.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let mut by_hand = b"codex-plugin-bundle-v1".to_vec();
        by_hand.extend(0_u64.to_le_bytes());
        by_hand.extend(b"directory");
        assert_eq!(
            plugin_content_hash(&empty).unwrap(),
            format!("sha256:{}", hex(&Sha256::digest(&by_hand)))
        );
        assert_eq!(
            plugin_content_hash(&empty).unwrap(),
            "sha256:968d5f81b21c4166cfc7011787e680b7c92fa796870fea9c115eb1dcbcc5cbc1"
        );
    }

    #[test]
    fn a_symlink_or_a_root_that_is_not_a_folder_has_no_content_hash() {
        let dir = TestDir::new("codex-trust");
        let root = dir.path().join("1.0.0");
        gold_tree(&root, "minimal");
        std::os::unix::fs::symlink("hooks/hooks.json", root.join("link")).unwrap();
        assert!(plugin_content_hash(&root).is_err());
        let linked_root = dir.path().join("linked");
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), &linked_root).unwrap();
        assert!(plugin_content_hash(&linked_root).is_err());
    }

    #[test]
    fn the_declaration_hash_matches_codex_byte_for_byte() {
        let dir = TestDir::new("codex-trust");
        let root = dir.path().join("1.0.0");
        gold_tree(&root, "minimal");
        let mut declared = declared_hooks(&root).unwrap();
        declared.sort_by(|a, b| a.key.cmp(&b.key));
        assert_eq!(
            declared,
            [
                Declared {
                    key: "nomo@nomo:hooks/hooks.json:pre_tool_use:0:0".to_owned(),
                    declaration_hash: GOLD_DECL_PRE_TOOL_USE.to_owned(),
                },
                Declared {
                    key: "nomo@nomo:hooks/hooks.json:stop:0:0".to_owned(),
                    declaration_hash: GOLD_DECL_STOP.to_owned(),
                },
            ]
        );
    }

    #[test]
    fn a_handler_field_the_port_does_not_hash_is_unknown_not_dropped() {
        for extra in [
            r#""onFailure": "block""#,
            r#""additionalContextLimit": 10"#,
            r#""bogus": 1"#,
        ] {
            let dir = TestDir::new("codex-trust");
            let root = dir.path().join("1.0.0");
            write(&root, ".codex-plugin/plugin.json", GOLD_MANIFEST.as_bytes());
            let hooks = format!(
                r#"{{"hooks": {{"Stop": [{{"hooks": [{{"type": "command", "command": "x", {extra}}}]}}]}}}}"#
            );
            write(&root, "hooks/hooks.json", hooks.as_bytes());
            assert_eq!(declared_hooks(&root), None, "{extra}");
        }
    }

    #[test]
    fn the_active_root_is_local_else_the_highest_real_folder() {
        let dir = TestDir::new("codex-trust");
        let base = dir.path().join("plugins/cache/nomo/nomo");
        fs::create_dir_all(base.join("2.5.10")).unwrap();
        fs::create_dir_all(base.join("2.5.9")).unwrap();
        std::os::unix::fs::symlink("2.5.9", base.join("9.9.9")).unwrap();
        assert_eq!(active_plugin_root(dir.path()), Some(base.join("2.5.10")));
        fs::create_dir_all(base.join("local")).unwrap();
        assert_eq!(active_plugin_root(dir.path()), Some(base.join("local")));
        fs::remove_dir(base.join("local")).unwrap();
        fs::create_dir_all(base.join("2.6.0-beta.1")).unwrap();
        assert_eq!(active_plugin_root(dir.path()), None);
    }

    #[test]
    fn the_config_reader_takes_codexs_own_shape_and_refuses_any_other() {
        let ours = "sha256:".to_owned() + &"a".repeat(64);
        let theirs = format!(
            "model = \"x\"\n[plugins.\"nomo@nomo\"]\nenabled = true # on\n\n[plugins.\"nomo-cc@nomo\"]\nenabled = false\n\n\
             [hooks.state]\n\n[hooks.state.\"nomo-cc@nomo:hooks/hooks.json:stop:0:0\"]\ntrusted_hash = \"junk\"\n\n\
             [hooks.state.\"nomo@nomo:hooks/codex-hooks.json:stop:0:0\"]\ntrusted_hash = \"{ours}\"\nenabled = true\n\
             trusted_content_hash = '{ours}'\nlater_field = 3\n"
        );
        let config = parse_config(&theirs).unwrap();
        assert_eq!(config.plugin_enabled, Some(true));
        assert_eq!(config.states.len(), 1);
        let state = &config.states["nomo@nomo:hooks/codex-hooks.json:stop:0:0"];
        assert_eq!(state.trusted_hash.as_deref(), Some(ours.as_str()));
        assert_eq!(state.trusted_content_hash.as_deref(), Some(ours.as_str()));
        assert_eq!(state.enabled, Some(true));

        let refused = [
            // inline / dotted spellings of our trust
            "[hooks]\nstate = { \"nomo@nomo:hooks/codex-hooks.json:stop:0:0\" = { trusted_hash = \"x\" } }\n".to_owned(),
            "hooks.state.\"nomo@nomo:hooks/codex-hooks.json:stop:0:0\".trusted_hash = \"x\"\n".to_owned(),
            // a key shape we do not know
            "[hooks.state.\"nomo@nomo:hooks/codex-hooks.json#0\"]\n".to_owned(),
            "[hooks.state.\"nomo@nomo:hooks/codex-hooks.json:on_launch:0:0\"]\n".to_owned(),
            // a hash scheme we do not know
            "[hooks.state.\"nomo@nomo:h.json:stop:0:0\"]\ntrusted_hash = \"blake3:00\"\n".to_owned(),
            format!("[hooks.state.\"nomo@nomo:h.json:stop:0:0\"]\ntrusted_hash = \"{ours}\"\ntrusted_hash = \"{ours}\"\n"),
            "[hooks.state.\"nomo@nomo:h.json:stop:0:0\"]\n\"trusted_hash\" = \"x\"\n".to_owned(),
            "[hooks.state.\"nomo@nomo:h.json:stop:0:0\"]\n[hooks.state.\"nomo@nomo:h.json:stop:0:0\"]\n".to_owned(),
            "[hooks.state.\"nomo@nomo:h.json:stop:0:0\".sub]\n".to_owned(),
            "[plugins.\"nomo@nomo\"]\nenabled = yes\n".to_owned(),
            "[[hooks.state]]\n".to_owned(),
        ];
        for text in &refused {
            assert_eq!(parse_config(text), None, "{text}");
        }
        // A header inside a multi-line string is text.
        let quoted = "notes = \"\"\"\n[plugins.\"nomo-cc@nomo\"]\n\"\"\"\n[plugins.\"nomo@nomo\"]\nenabled = true\n";
        assert_eq!(parse_config(quoted).unwrap().plugin_enabled, Some(true));
    }

    /// A Codex home holding the gold plugin as `nomo@nomo` with the given `[hooks.state]` lines.
    struct Home {
        dir: TestDir,
    }

    impl Home {
        fn new() -> Self {
            let home = Home {
                dir: TestDir::new("codex-trust"),
            };
            gold_tree(&home.root(), "minimal");
            home
        }
        fn root(&self) -> PathBuf {
            self.dir.path().join("plugins/cache/nomo/nomo/2.5.5")
        }
        fn config(&self, states: &[(&str, &str, &str)]) {
            let mut text = "[plugins.\"nomo@nomo\"]\nenabled = true\n".to_owned();
            for (event, decl, content) in states {
                write!(text,
                    "\n[hooks.state.\"nomo@nomo:hooks/hooks.json:{event}:0:0\"]\ntrusted_hash = \"{decl}\"\ntrusted_content_hash = \"{content}\"\n"
                ).unwrap();
            }
            fs::write(self.dir.path().join("config.toml"), text).unwrap();
        }
        fn check(&self) -> CodexHooks {
            check(self.dir.path())
        }
    }

    #[test]
    fn trusted_needs_retrust_and_untrusted_follow_codexs_own_check() {
        let home = Home::new();
        let both = |content: &str| {
            home.config(&[
                ("pre_tool_use", GOLD_DECL_PRE_TOOL_USE, content),
                ("stop", GOLD_DECL_STOP, content),
            ]);
        };
        both(GOLD_MINIMAL);
        assert_eq!(home.check(), CodexHooks::Trusted);
        // Any file in the folder changes: every hook is held.
        write(&home.root(), "dist/new.js", b"x");
        assert_eq!(home.check(), CodexHooks::NeedsRetrust);
        both(&plugin_content_hash(&home.root()).unwrap());
        assert_eq!(home.check(), CodexHooks::Trusted);
        // A newly declared hook nobody trusted yet, next to trusted ones.
        home.config(&[(
            "stop",
            GOLD_DECL_STOP,
            &plugin_content_hash(&home.root()).unwrap(),
        )]);
        assert_eq!(home.check(), CodexHooks::NeedsRetrust);
        // Nothing trusted at all.
        home.config(&[]);
        assert_eq!(home.check(), CodexHooks::Untrusted);
    }

    #[test]
    fn a_changed_declaration_needs_a_retrust_and_a_declaration_only_mismatch_is_unknown() {
        let home = Home::new();
        home.config(&[
            ("pre_tool_use", GOLD_DECL_PRE_TOOL_USE, GOLD_MINIMAL),
            ("stop", GOLD_DECL_STOP, GOLD_MINIMAL),
        ]);
        // The plugin's own declaration changes (a new timeout): the folder changed too → re-trust.
        write(
            &home.root(),
            "hooks/hooks.json",
            GOLD_HOOKS
                .replace("\"timeout\": 5", "\"timeout\": 6")
                .as_bytes(),
        );
        assert_eq!(home.check(), CodexHooks::NeedsRetrust);
        // Folder unchanged but the stored declaration hash differs: Codex's recipe or our port? Unknown.
        gold_tree(&home.root(), "minimal");
        let other = "sha256:".to_owned() + &"b".repeat(64);
        home.config(&[
            ("pre_tool_use", GOLD_DECL_PRE_TOOL_USE, GOLD_MINIMAL),
            ("stop", &other, GOLD_MINIMAL),
        ]);
        assert_eq!(home.check(), CodexHooks::Unknown);
    }

    #[test]
    fn anything_uncertain_is_unknown() {
        // No Codex at all.
        let dir = TestDir::new("codex-trust");
        assert_eq!(check(&dir.path().join("absent")), CodexHooks::Unknown);
        let home = Home::new();
        // Garbage config, a disabled plugin, no plugin section.
        for text in [
            "[plugins.\"nomo@nomo\"\nenabled = true\n",
            "[plugins.\"nomo@nomo\"]\nenabled = false\n",
            "[plugins.\"github@openai-curated\"]\nenabled = true\n",
        ] {
            fs::write(home.dir.path().join("config.toml"), text).unwrap();
            assert_eq!(home.check(), CodexHooks::Unknown, "{text}");
        }
        // A legacy approval with no content hash.
        fs::write(
            home.dir.path().join("config.toml"),
            format!("[plugins.\"nomo@nomo\"]\nenabled = true\n[hooks.state.\"nomo@nomo:hooks/hooks.json:stop:0:0\"]\ntrusted_hash = \"{GOLD_DECL_STOP}\"\n"),
        )
        .unwrap();
        assert_eq!(home.check(), CodexHooks::Unknown);
        // A symlink in the folder: Codex cannot fingerprint it either.
        home.config(&[
            ("pre_tool_use", GOLD_DECL_PRE_TOOL_USE, GOLD_MINIMAL),
            ("stop", GOLD_DECL_STOP, GOLD_MINIMAL),
        ]);
        std::os::unix::fs::symlink("hooks", home.root().join("link")).unwrap();
        assert_eq!(home.check(), CodexHooks::Unknown);
    }

    #[test]
    fn the_stale_claude_plugin_entries_are_never_read() {
        let home = Home::new();
        let mut text = "[plugins.\"nomo@nomo\"]\nenabled = true\n[plugins.\"nomo-cc@nomo\"]\nenabled = false\n".to_owned();
        for event in ["pre_tool_use", "stop", "session_start"] {
            write!(text,
                "[hooks.state.\"nomo-cc@nomo:hooks/hooks.json:{event}:0:0\"]\ntrusted_hash = \"sha256:{}\"\n",
                "0".repeat(64)
            ).unwrap();
        }
        for (event, decl) in [
            ("pre_tool_use", GOLD_DECL_PRE_TOOL_USE),
            ("stop", GOLD_DECL_STOP),
        ] {
            write!(text,
                "[hooks.state.\"nomo@nomo:hooks/hooks.json:{event}:0:0\"]\ntrusted_hash = \"{decl}\"\ntrusted_content_hash = \"{GOLD_MINIMAL}\"\n"
            ).unwrap();
        }
        // A stale entry for a group the plugin no longer declares is ignored too.
        write!(text,
            "[hooks.state.\"nomo@nomo:hooks/hooks.json:pre_tool_use:1:0\"]\ntrusted_hash = \"{GOLD_DECL_STOP}\"\n"
        ).unwrap();
        fs::write(home.dir.path().join("config.toml"), text).unwrap();
        assert_eq!(home.check(), CodexHooks::Trusted);
    }

    #[test]
    fn the_watch_rehashes_only_on_a_signal_or_the_safety_recheck() {
        let home = Home::new();
        home.config(&[
            ("pre_tool_use", GOLD_DECL_PRE_TOOL_USE, GOLD_MINIMAL),
            ("stop", GOLD_DECL_STOP, GOLD_MINIMAL),
        ]);
        let mut watch = TrustWatch::new(home.dir.path().to_path_buf());
        let t0 = UnixMillis(1_000_000);
        assert_eq!(watch.current(t0), CodexHooks::Trusted);
        // A nested edit no signal sees: the cached verdict stands until the safety re-check.
        write(&home.root(), "hooks/extra.txt", b"x");
        assert_eq!(watch.current(UnixMillis(t0.0 + 1)), CodexHooks::Trusted);
        assert_eq!(
            watch.current(UnixMillis(t0.0 + TRUST_RECHECK_MS)),
            CodexHooks::NeedsRetrust
        );
        // A Trust rewrites config.toml: seen at once.
        home.config(&[
            (
                "pre_tool_use",
                GOLD_DECL_PRE_TOOL_USE,
                &plugin_content_hash(&home.root()).unwrap(),
            ),
            (
                "stop",
                GOLD_DECL_STOP,
                &plugin_content_hash(&home.root()).unwrap(),
            ),
        ]);
        assert_eq!(
            watch.current(UnixMillis(t0.0 + TRUST_RECHECK_MS + 1)),
            CodexHooks::Trusted
        );
        // An update replaces the version folder: seen at once.
        fs::rename(home.root(), home.dir.path().join("old")).unwrap();
        gold_tree(&home.root(), "nested");
        assert_eq!(
            watch.current(UnixMillis(t0.0 + TRUST_RECHECK_MS + 2)),
            CodexHooks::NeedsRetrust
        );
    }
}
