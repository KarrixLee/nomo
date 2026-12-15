//! What an Always-allow tap really grants (`permissionGrant`, display only), and Claude Code's own rule
//! suggestions narrowed to this session (`permission.ts` `grantEntry`, `joinGrant`, `tildePath`,
//! `foldersGrant`, `ruleGrant`, `claudeGrantText`, `sessionScopedSuggestions`).
//!
//! Computed at hold time from the SAME inputs the answer line is built from ([`session_scoped_suggestions`]
//! feeds both), so the phone's label and the rule the agent receives cannot drift. Wire format (plugin
//! README "Approval holds"): `"" | entry ("\n" entry)*`, `entry = kind | kind ":" literal`.

use std::collections::HashSet;

use serde_json::Value;

use crate::base::json::{JsonObject, set_key};
use crate::base::jsstr::{utf16_len, utf16_prefix};

use super::card::is_shell_tool;

/// A grant literal's cap (UTF-16 units, ellipsis included).
const GRANT_LITERAL_MAX: usize = 80;
/// The whole grant's cap; past it the grant collapses to `similar` rather than understate itself.
const GRANT_MAX: usize = 240;

/// `grantEntry`: `kind`, or `kind:literal` with control characters turned into spaces and the literal
/// capped; an empty literal is `similar`.
pub fn grant_entry(kind: &str, literal: Option<&str>) -> String {
    let Some(literal) = literal else {
        return kind.to_owned();
    };
    let clean: String = literal
        .chars()
        .map(|c| {
            if c <= '\u{1f}' || c == '\u{7f}' {
                ' '
            } else {
                c
            }
        })
        .collect();
    if clean.is_empty() {
        return "similar".to_owned();
    }
    if utf16_len(&clean) <= GRANT_LITERAL_MAX {
        format!("{kind}:{clean}")
    } else {
        format!("{kind}:{}…", utf16_prefix(&clean, GRANT_LITERAL_MAX - 1))
    }
}

/// `joinGrant`: deduped, `"\n"`-joined; any `similar`, or a value over the cap, collapses to `similar`.
pub fn join_grant(entries: &[String]) -> String {
    let mut seen = HashSet::new();
    let uniq: Vec<&str> = entries
        .iter()
        .map(String::as_str)
        .filter(|e| !e.is_empty() && seen.insert(*e))
        .collect();
    if uniq.contains(&"similar") {
        return "similar".to_owned();
    }
    let out = uniq.join("\n");
    if utf16_len(&out) <= GRANT_MAX {
        out
    } else {
        "similar".to_owned()
    }
}

/// `tildePath`: `/Users/me/x` → `~/x` (display only).
pub fn tilde_path<'a>(path: &'a str, home: &str) -> std::borrow::Cow<'a, str> {
    if !home.is_empty()
        && (path == home
            || path
                .strip_prefix(home)
                .is_some_and(|rest| rest.starts_with('/')))
    {
        std::borrow::Cow::Owned(format!("~{}", path.get(home.len()..).unwrap_or("")))
    } else {
        std::borrow::Cow::Borrowed(path)
    }
}

/// `foldersGrant`: `dir:<path>` for one folder, `dirs:<N>` for more, `""` for none.
pub fn folders_grant(dirs: &[&str], home: &str) -> String {
    match dirs {
        [] => String::new(),
        [one] => grant_entry("dir", Some(&tilde_path(one, home))),
        many => grant_entry("dirs", Some(&many.len().to_string())),
    }
}

fn is_edit_tool(tool: &str) -> bool {
    matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
}

fn text<'a>(obj: &'a JsonObject, key: &str) -> &'a str {
    obj.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `ruleGrant`: one `addRules` rule as a grant entry.
fn rule_grant(rule: &JsonObject) -> String {
    let tool = text(rule, "toolName");
    let content = text(rule, "ruleContent");
    if content.is_empty() {
        return if tool == "ExitPlanMode" {
            "plans".to_owned()
        } else {
            grant_entry("tool", Some(tool))
        };
    }
    if is_shell_tool(tool) {
        if let Some(prefix) = content.strip_suffix(":*") {
            return grant_entry("cmd", Some(prefix));
        }
        // A `*` anywhere else is a wildcard (`npm run *`): never "this command", show the rule itself.
        return if content.contains('*') {
            grant_entry("cmd", Some(content))
        } else {
            "exact".to_owned()
        };
    }
    if tool == "WebFetch"
        && let Some(host) = content.strip_prefix("domain:")
    {
        return grant_entry("domain", Some(host));
    }
    if is_edit_tool(tool) {
        return grant_entry("edit", Some(content));
    }
    "similar".to_owned()
}

/// `MODE_GRANT`, as a closed table: a mode outside it is `similar` (plan 5.6 D19: TypeScript's plain object
/// also answers `toString`, `__proto__` and friends, which no agent sends).
fn mode_grant(mode: &str) -> &'static str {
    match mode {
        "acceptEdits" => "edits",
        "plan" => "planmode",
        "auto" => "automode",
        _ => "similar",
    }
}

fn non_empty_array(v: Option<&Value>) -> bool {
    v.and_then(Value::as_array).is_some_and(|a| !a.is_empty())
}

/// `sessionScopedSuggestions` (NOM-124): Claude Code's suggestions narrowed to allow `addRules`,
/// `addDirectories`, and `setMode` except `bypassPermissions`/`dontAsk`, each FORCED to
/// `destination:"session"` (CC builds Bash-prefix suggestions with `localSettings`, which would persist the
/// rule beyond the "(this session)" grant the phone shows).
pub fn session_scoped_suggestions(suggestions: Option<&Value>) -> Vec<JsonObject> {
    let Some(Value::Array(all)) = suggestions else {
        return Vec::new();
    };
    all.iter()
        .filter_map(Value::as_object)
        .filter(|s| match s.get("type").and_then(Value::as_str) {
            Some("addRules") => {
                s.get("behavior").and_then(Value::as_str) == Some("allow")
                    && non_empty_array(s.get("rules"))
            }
            Some("addDirectories") => non_empty_array(s.get("directories")),
            Some("setMode") => s
                .get("mode")
                .and_then(Value::as_str)
                .is_some_and(|m| m != "bypassPermissions" && m != "dontAsk"),
            _ => false,
        })
        .map(|s| {
            // The answer line owns its copy of each surviving suggestion: it is echoed whole, re-scoped.
            let mut scoped = s.clone();
            set_key(&mut scoped, "destination", Value::from("session"));
            scoped
        })
        .collect()
}

/// `claudeGrantText`: Claude Code's grant for an Always-allow tap, mirroring the answer line exactly. No
/// suggestions → the whole tool (`plans` for `ExitPlanMode`); suggestions that all fail the filter → `""`.
pub fn claude_grant_text(tool_name: &str, suggestions: Option<&Value>, home: &str) -> String {
    if !non_empty_array(suggestions) {
        return if tool_name == "ExitPlanMode" {
            "plans".to_owned()
        } else {
            grant_entry("tool", Some(tool_name))
        };
    }
    let mut entries = Vec::new();
    for s in session_scoped_suggestions(suggestions) {
        match s.get("type").and_then(Value::as_str) {
            Some("addRules") => {
                if let Some(Value::Array(rules)) = s.get("rules") {
                    entries.extend(rules.iter().filter_map(Value::as_object).map(rule_grant));
                }
            }
            Some("addDirectories") => {
                let dirs: Vec<&str> = s
                    .get("directories")
                    .and_then(Value::as_array)
                    .map_or_else(Vec::new, |d| d.iter().filter_map(Value::as_str).collect());
                entries.push(folders_grant(&dirs, home));
            }
            _ => entries.push(mode_grant(text(&s, "mode")).to_owned()),
        }
    }
    join_grant(&entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(json: &str) -> Value {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn entries_clean_and_cap_literals() {
        assert_eq!(grant_entry("exact", None), "exact");
        assert_eq!(grant_entry("cmd", Some("a\tb\u{7f}")), "cmd:a b ");
        assert_eq!(grant_entry("tool", Some("")), "similar");
        let long = grant_entry("cmd", Some(&"x".repeat(100)));
        assert_eq!(long, format!("cmd:{}…", "x".repeat(79)));
    }

    #[test]
    fn join_dedupes_and_collapses() {
        let e = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            join_grant(&e(&["cmd:a", "", "cmd:a", "edits"])),
            "cmd:a\nedits"
        );
        assert_eq!(join_grant(&e(&["cmd:a", "similar"])), "similar");
        assert_eq!(join_grant(&e(&[&"x".repeat(241)])), "similar");
        assert_eq!(join_grant(&[]), "");
    }

    #[test]
    fn claude_grants_mirror_the_answer_line() {
        let home = "/Users/me";
        assert_eq!(claude_grant_text("Bash", None, home), "tool:Bash");
        assert_eq!(
            claude_grant_text("ExitPlanMode", Some(&v("[]")), home),
            "plans"
        );
        let s = v(
            r#"[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"bun test:*"}],"behavior":"allow","destination":"localSettings"},
                   {"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"rm:*"}],"behavior":"deny"},
                   {"type":"setMode","mode":"bypassPermissions"},
                   {"type":"addDirectories","directories":["/Users/me/x"]},
                   {"type":"setMode","mode":"acceptEdits"}]"#,
        );
        assert_eq!(
            claude_grant_text("Bash", Some(&s), home),
            "cmd:bun test\ndir:~/x\nedits"
        );
        let denied = v(
            r#"[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"rm:*"}],"behavior":"deny"}]"#,
        );
        assert_eq!(claude_grant_text("Bash", Some(&denied), home), "");
        let scoped = session_scoped_suggestions(Some(&s));
        assert_eq!(scoped.len(), 3);
        assert_eq!(
            crate::base::json::to_js_json(&scoped[0]).unwrap(),
            r#"{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"bun test:*"}],"behavior":"allow","destination":"session"}"#
        );
    }

    #[test]
    fn rule_kinds() {
        let r = |tool: &str, content: &str| {
            rule_grant(
                v(&format!(
                    r#"{{"toolName":"{tool}","ruleContent":"{content}"}}"#
                ))
                .as_object()
                .unwrap(),
            )
        };
        assert_eq!(r("Bash", "git status"), "exact");
        assert_eq!(r("Bash", "npm run *"), "cmd:npm run *");
        assert_eq!(r("PowerShell", "Get-ChildItem:*"), "cmd:Get-ChildItem");
        assert_eq!(r("WebFetch", "domain:x.dev"), "domain:x.dev");
        assert_eq!(r("Edit", "src/**"), "edit:src/**");
        assert_eq!(r("Read", "x"), "similar");
        assert_eq!(r("Read", ""), "tool:Read");
        assert_eq!(tilde_path("/Users/me", "/Users/me"), "~");
        assert_eq!(tilde_path("/Users/meow", "/Users/me"), "/Users/meow");
    }
}
