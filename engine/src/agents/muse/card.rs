//! The card of one Muse Code approval: what the phone shows before it may say yes. Both routes build theirs here
//! (`ask.rs` from a pending approval, `approval.rs` from a hook's tool call).
//!
//! NOTHING IS LEFT OUT SILENTLY: the whole text goes to the shared hold, which fits it and counts what it cut.
//! Every text from Muse is untrusted and passes [`shown`]. What Muse says ABOUT the request stands before the
//! command or the change, where that text can neither push it off the card nor imitate it.

use std::path::Path;

use serde_json::{Value, json};

use super::hook;
use super::msp::{Approval, Requirement, Stage};
use super::shown::{shown, shown_line};
use crate::base::json::{JsonObject, parse_object, to_js_json};
use crate::base::jsstr::{code_point_len, code_point_prefix};
use crate::hold::diff::{build_permission_diff, render_v4a};
use crate::hold::grant::grant_entry;

/// A tool's name on a card, in code points.
const NAME_MAX: usize = 80;
/// An argument this long stands after the command instead of before it, and a fact is cut there (and says so).
const LINE_MAX: usize = 300;

/// The card for one pending request, in the shape the shared hold builds cards from.
#[derive(Clone, PartialEq)]
pub struct Card {
    pub tool_name: String,
    pub tool_input: JsonObject,
    pub detail: Option<String>,
    /// What Always allow would save for this project (`permissionProjectGrant`).
    pub project_grant: Option<String>,
    /// What the phone may offer beside the answer.
    pub controls: Value,
}

/// It holds the request's own text: `Debug` names only the tool.
impl std::fmt::Debug for Card {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Card")
            .field("tool_name", &self.tool_name)
            .finish_non_exhaustive()
    }
}

/// The choices of one approval the phone can make. Never one Muse did not offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices {
    pub allow: String,
    pub deny: String,
    pub deny_takes_note: bool,
    /// Its id, and the rule Muse says it would save.
    pub always: Option<(String, Option<String>)>,
}

/// `None` when Muse offers no plain yes or no plain no: then the phone is not asked.
pub fn choices(approval: &Approval) -> Option<Choices> {
    let find = |decisions: &[&str], scope: &str, note: bool| {
        approval.choices.iter().find(|c| {
            decisions.contains(&c.decision.as_str())
                && c.scope == scope
                && (!note || c.accepts_feedback)
        })
    };
    let allow = find(&["approved"], "once", false)?;
    let no = ["denied", "abort"];
    let deny = find(&no, "once", true).or_else(|| find(&no, "once", false))?;
    Some(Choices {
        allow: allow.id.clone(),
        deny: deny.id.clone(),
        deny_takes_note: deny.accepts_feedback,
        always: find(&["approvedPolicyAmendment"], "localPersistent", false)
            .map(|c| (c.id.clone(), c.rule_preview.clone())),
    })
}

fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(o) => o,
        _ => JsonObject::new(),
    }
}

/// At most `max` code points, `…` included when cut.
fn capped(text: &str, max: usize) -> String {
    if code_point_len(text) <= max {
        text.to_owned()
    } else {
        format!("{}…", code_point_prefix(text, max - 1))
    }
}

/// A tool's own name. One that the phone would draw as something else (Claude Code's question and plan cards)
/// says that it is a tool.
fn tool_title(name: &str) -> String {
    let name = capped(&shown_line(name), NAME_MAX);
    match name.as_str() {
        "AskUserQuestion" | "request_user_input" | "question" | "ExitPlanMode" => {
            format!("{name} (tool)")
        }
        _ => name,
    }
}

// ---- a tool call as a card ----------------------------------------------------------------------------

/// One tool call, drawn: its name and input in the shared card's terms, the text under it, and the arguments
/// neither of them shows.
#[derive(PartialEq)]
pub struct Drawn {
    pub tool_name: String,
    pub tool_input: JsonObject,
    /// The command or the change; empty when only the arguments can say it.
    pub body: String,
    pub rest: JsonObject,
}

impl std::fmt::Debug for Drawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drawn")
            .field("tool_name", &self.tool_name)
            .finish_non_exhaustive()
    }
}

/// `args` without `keys`.
fn without(args: &JsonObject, keys: &[&str]) -> JsonObject {
    args.iter()
        .filter(|(k, _)| !keys.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The one of `keys` that `args` has, and its text. Two of them: which one counts is Muse's secret, so neither.
fn one_of<'k, 'a>(args: &'a JsonObject, keys: &[&'k str]) -> Option<(&'k str, &'a str)> {
    let mut found = keys
        .iter()
        .filter_map(|k| Some((*k, args.get(*k)?.as_str()?)));
    found.next().filter(|_| found.next().is_none())
}

/// The change a file tool would make, in the input shape of the shared diff. `None` for anything that is not
/// exactly the shape this build knows: then every argument is shown as it is.
fn change(
    tool: &str,
    args: &JsonObject,
    folder: &str,
) -> Option<(&'static str, Value, Vec<&'static str>)> {
    const PATH: [&str; 2] = ["path", "file_path"];
    const OLD: [&str; 6] = ["find", "search", "old", "old_string", "old_text", "target"];
    const NEW: [&str; 5] = ["replace", "new", "new_string", "new_text", "replacement"];
    if tool == "apply_patch" {
        let (key, patch) = one_of(args, &["patch", "input"])?;
        return Some(("apply_patch", json!({ "command": shown(patch) }), vec![key]));
    }
    let (path_key, path) = one_of(args, &PATH)?;
    // A name that hides something is not looked up on disk: the arguments say it in full.
    if path.is_empty() || shown_line(path) != path {
        return None;
    }
    let path = if Path::new(path).is_absolute() {
        path.to_owned()
    } else if Path::new(folder).is_absolute() {
        Path::new(folder).join(path).to_string_lossy().into_owned()
    } else {
        return None;
    };
    let pair = |args: &JsonObject| {
        let (old_key, old) = one_of(args, &OLD)?;
        let (new_key, new) = one_of(args, &NEW)?;
        let pair = json!({ "old_string": shown(old), "new_string": shown(new) });
        Some((pair, old_key, new_key))
    };
    match tool {
        "write_file" => {
            let content = args.get("content")?.as_str()?;
            let input = json!({ "file_path": path, "content": shown(content) });
            Some(("Write", input, vec![path_key, "content"]))
        }
        "edit_file" => {
            if let Some(edits) = args.get("edits") {
                let edits: Option<Vec<Value>> = edits
                    .as_array()?
                    .iter()
                    .map(|e| {
                        let e = e.as_object()?;
                        let (edit, old_key, new_key) = pair(e)?;
                        without(e, &[old_key, new_key]).is_empty().then_some(edit)
                    })
                    .collect();
                let input = json!({ "file_path": path, "edits": edits? });
                return Some(("MultiEdit", input, vec![path_key, "edits"]));
            }
            let (edit, old_key, new_key) = pair(args)?;
            let mut input = object(edit);
            input.insert("file_path".to_owned(), path.into());
            Some(("Edit", input.into(), vec![path_key, old_key, new_key]))
        }
        _ => None,
    }
}

/// Draw a call of Muse's tool `tool` with `args`, made in `folder`. Only Muse's own shell tools are a command;
/// its file tools are the change they make; everything else is its real name and every argument.
pub fn draw(tool: &str, args: &JsonObject, folder: &str) -> Drawn {
    let shell = match tool {
        "bash" | "shell" => Some("Bash"),
        "powershell" => Some("PowerShell"),
        _ => None,
    };
    if let (Some(name), Some(command)) = (shell, args.get("command").and_then(Value::as_str))
        && !command.is_empty()
    {
        let command = shown(command).into_owned();
        let mut input = object(json!({ "command": command }));
        let described = args.get("description").and_then(Value::as_str);
        if let Some(words) = described.filter(|d| !d.is_empty()) {
            input.insert("description".to_owned(), shown_line(words).into());
        }
        // How long Muse waits before it looks again changes nothing about the command.
        let mut known = vec!["command", "yield_time_ms"];
        known.extend(described.map(|_| "description"));
        return Drawn {
            tool_name: name.to_owned(),
            tool_input: input,
            body: command,
            rest: without(args, &known),
        };
    }
    if let Some((name, input, known)) = change(tool, args, folder) {
        let input = object(input);
        if let Some(files) = build_permission_diff(name, &input) {
            return Drawn {
                tool_name: name.to_owned(),
                body: render_v4a(&files),
                tool_input: input,
                rest: without(args, &known),
            };
        }
    }
    Drawn {
        tool_name: tool_title(tool),
        tool_input: JsonObject::new(),
        body: String::new(),
        rest: args.clone(),
    }
}

/// The text of a card: `facts`, then the short arguments, then the body, then the long ones.
fn detail(facts: Vec<String>, body: &str, rest: &JsonObject) -> String {
    let mut head = facts;
    let mut parts = Vec::new();
    if body.is_empty() {
        // The arguments are the request: as JSON, whose quotes show where each one ends.
        if !rest.is_empty() {
            parts.push(shown(&serde_json::to_string_pretty(rest).unwrap_or_default()).into_owned());
        }
    } else {
        parts.push(body.to_owned());
        for (key, value) in rest {
            let line = shown_line(&format!(
                "{key}: {}",
                value
                    .as_str()
                    .map_or_else(|| to_js_json(value).unwrap_or_default(), str::to_owned)
            ));
            if code_point_len(&line) <= LINE_MAX {
                head.push(line);
            } else {
                parts.push(line);
            }
        }
    }
    if !head.is_empty() {
        parts.insert(0, head.join("\n"));
    }
    parts.join("\n\n")
}

/// The card of a tool call Muse has not asked about yet (the fallback): allow, deny, deny with a note.
pub fn call_card(tool: &str, args: &JsonObject, folder: &str) -> Card {
    let drawn = draw(tool, args, folder);
    Card {
        detail: Some(detail(Vec::new(), &drawn.body, &drawn.rest)),
        tool_name: drawn.tool_name,
        tool_input: drawn.tool_input,
        project_grant: None,
        controls: hook::controls(false),
    }
}

// ---- a pending approval -------------------------------------------------------------------------------

/// The parts of a command one Allow answers: the one Muse asks about now and every open one after it. Alone when
/// Muse names a part this list does not have.
pub fn covered(approval: &Approval) -> Vec<&Requirement> {
    let stages = &approval.subject.stages;
    let Some(at) = stages
        .iter()
        .position(|s| s.requirement == approval.requirement)
    else {
        return vec![&approval.requirement];
    };
    stages
        .iter()
        .enumerate()
        .skip(at)
        .filter(|(i, s)| *i == at || s.open())
        .map(|(_, s)| &s.requirement)
        .collect()
}

/// Past the first part, which ones an Allow answers, in words: the terminal has answered the others.
fn part_words(approval: &Approval) -> Option<String> {
    let stages = &approval.subject.stages;
    if stages.is_empty() {
        return None;
    }
    let numbered: Vec<(usize, &Stage)> = covered(approval)
        .into_iter()
        .filter_map(|r| {
            let at = stages.iter().position(|s| s.requirement == *r)?;
            Some((at + 1, stages.get(at)?))
        })
        .collect();
    let (Some((first, _)), Some((last, _))) = (numbered.first(), numbered.last()) else {
        return Some("One part of this command".to_owned());
    };
    if *first == 1 {
        return None;
    }
    let of = stages.len();
    let numbers = if numbered.len() == 1 {
        format!("Part {first}")
    } else if last - first + 1 == numbered.len() {
        format!("Parts {first}–{last}")
    } else {
        let all: Vec<String> = numbered.iter().map(|(n, _)| n.to_string()).collect();
        format!("Parts {}", all.join(", "))
    };
    let commands: Vec<String> = numbered
        .iter()
        .map(|(_, s)| {
            let more = if s.argv_complete { "" } else { " …" };
            format!("{}{more}", s.argv.join(" "))
        })
        .collect();
    Some(shown_line(&format!(
        "{numbers} of {of}: {}",
        commands.join("; ")
    )))
}

/// Programs that run whatever they are given: a rule for one of them is a rule for everything.
fn runs_anything(program: &str) -> bool {
    const NAMES: [&str; 47] = [
        "sh",
        "bash",
        "zsh",
        "fish",
        "dash",
        "ksh",
        "csh",
        "tcsh",
        "pwsh",
        "powershell",
        "cmd",
        "wsl",
        "busybox",
        "node",
        "bun",
        "bunx",
        "npx",
        "deno",
        "ruby",
        "perl",
        "php",
        "lua",
        "osascript",
        "tclsh",
        "rscript",
        "awk",
        "env",
        "sudo",
        "doas",
        "su",
        "xargs",
        "nohup",
        "nice",
        "time",
        "timeout",
        "command",
        "exec",
        "eval",
        "source",
        ".",
        "uv",
        "uvx",
        "pipx",
        "ssh",
        "script",
        "nomo",
        "nomo-ai",
    ];
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    NAMES.contains(&name) || name.starts_with("python") || name.starts_with("nomo-")
}

/// The rule Always allow would save, when it can be shown for what it is: this project only, plain words, the
/// ones Muse itself says it would save.
fn rule(approval: &Approval, preview: Option<&str>) -> Option<String> {
    let stage = approval
        .subject
        .stages
        .iter()
        .find(|s| s.requirement == approval.requirement)?;
    let words = &stage.suggested.as_ref()?.argv;
    let program = words.first()?;
    let plain =
        |w: &String| !w.is_empty() && !w.contains(char::is_whitespace) && shown_line(w) == *w;
    if !stage.argv_complete
        || !words.iter().all(plain)
        || !stage.argv.starts_with(words)
        || program.contains('=')
        || runs_anything(program)
    {
        return None;
    }
    let prefix = words.join(" ");
    let same = preview.is_none_or(|p| {
        p.strip_prefix("Always allow in this workspace: ").map(|r| {
            r.strip_suffix(" ...")
                .or_else(|| r.strip_suffix(" …"))
                .unwrap_or(r)
        }) == Some(prefix.as_str())
    });
    same.then(|| grant_entry("cmd", Some(&prefix)))
}

/// What Muse says about the request, a line each.
fn facts(approval: &Approval) -> Vec<String> {
    let line =
        |label: &str, text: &str| capped(&format!("{label}: {}", shown_line(text)), LINE_MAX);
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    let mut out = Vec::new();
    if approval.protected_write {
        out.push("Protected: this changes a file Muse guards".to_owned());
    }
    let reason = approval
        .reviewer_reason
        .as_deref()
        .filter(|r| !r.is_empty());
    if let Some(reason) = reason {
        out.push(line("Muse's reviewer", reason));
    } else if approval.judge_escalated {
        out.push("Muse's reviewer left this to you".to_owned());
    }
    if let Some(from) = approval.subagent_origin.as_ref().filter(|v| !v.is_null()) {
        let name = text(from, "subagentId").unwrap_or_default();
        out.push(line("Asked by a subagent", &name));
    }
    if let Some(origin) = approval.subject.origin.as_ref().filter(|v| !v.is_null()) {
        let what = text(origin, "command")
            .or_else(|| text(origin, "url"))
            .unwrap_or_else(|| to_js_json(origin).unwrap_or_default());
        out.push(line("Comes from", &what));
    }
    out
}

/// The tool, its input and the text for a shell command.
fn shell_parts(
    approval: &Approval,
    args: Option<JsonObject>,
    facts: Vec<String>,
    folder: &str,
) -> Option<(String, JsonObject, String)> {
    let shell = match approval.tool_name.as_deref() {
        Some("powershell") => "powershell",
        _ => "bash",
    };
    let command = approval
        .subject
        .command
        .as_deref()
        .filter(|c| !c.is_empty())?;
    let args_unread = args.is_none() && !approval.raw_args.is_empty();
    let mut call = args.unwrap_or_default();
    // The command Muse asks about is the one on the card. Arguments that say another one are shown too.
    let said = call.get("command").and_then(Value::as_str);
    if said.is_some_and(|c| c != command) {
        let said = said.unwrap_or_default().to_owned();
        call.insert("command in the arguments".to_owned(), said.into());
    }
    if args_unread {
        call.insert("arguments".to_owned(), approval.raw_args.as_str().into());
    }
    call.insert("command".to_owned(), command.into());
    let mut drawn = draw(shell, &call, folder);
    if let Some(words) = part_words(approval) {
        drawn
            .tool_input
            .insert("description".to_owned(), words.into());
    }
    let detail = detail(facts, &drawn.body, &drawn.rest);
    Some((drawn.tool_name, drawn.tool_input, detail))
}

/// The card for an approval, or `None` for a request the phone must not answer. `folder` is the session's.
pub fn approval_card(approval: &Approval, offered: &Choices, folder: &str) -> Option<Card> {
    let subject = &approval.subject;
    let text = |v: &Option<String>| v.as_deref().filter(|t| !t.is_empty()).map(shown_line);
    let folder = subject.workspace_root.as_deref().unwrap_or(folder);
    let args = parse_object(&approval.raw_args);
    let mut facts = facts(approval);
    let tool = approval.tool_name.as_deref().unwrap_or("");
    // What was called, for a request about one thing it wants to do.
    let whole = |mut facts: Vec<String>, what: String| {
        facts.push(what);
        if !tool.is_empty() {
            facts.push(format!("Tool: {}", tool_title(tool)));
        }
        let raw = match &args {
            Some(args) => detail(Vec::new(), "", args),
            None => shown(&approval.raw_args).into_owned(),
        };
        if !raw.is_empty() {
            facts.push(String::new());
            facts.push(raw);
        }
        facts.join("\n")
    };
    let (tool_name, tool_input, detail) = match subject.kind.as_str() {
        "shell" => shell_parts(approval, args, facts, folder)?,
        "fileAccess" => {
            let path = text(&subject.path)?;
            let name = match subject.access.as_deref() {
                Some("read") => "Read",
                Some("write") => "Edit",
                _ => return None,
            };
            let drawn = args
                .as_ref()
                .filter(|_| name == "Edit")
                .map(|args| draw(tool, args, folder))
                .filter(|d| {
                    matches!(
                        d.tool_name.as_str(),
                        "Write" | "Edit" | "MultiEdit" | "apply_patch"
                    )
                })
                .filter(|d| !d.body.is_empty());
            if let Some(drawn) = drawn {
                facts.push(format!("File: {path}"));
                let detail = detail(facts, &drawn.body, &drawn.rest);
                (drawn.tool_name, drawn.tool_input, detail)
            } else {
                let input = object(json!({ "file_path": path }));
                (name.to_owned(), input, whole(facts, path))
            }
        }
        "network" => {
            let port = subject.port.map_or_else(String::new, |p| format!(":{p}"));
            let protocol = text(&subject.protocol).map_or_else(String::new, |p| format!(" ({p})"));
            let what = format!("{}{port}{protocol}", text(&subject.host)?);
            ("Network".to_owned(), JsonObject::new(), whole(facts, what))
        }
        "unixSocket" => {
            let what = text(&subject.path)?;
            ("Socket".to_owned(), JsonObject::new(), whole(facts, what))
        }
        "process" => {
            let access = text(&subject.access).unwrap_or_else(|| "control".to_owned());
            let what = format!("{access} {}", text(&subject.target)?);
            ("Process".to_owned(), JsonObject::new(), whole(facts, what))
        }
        "tool" => {
            let name = subject.tool_name.as_deref().filter(|n| !n.is_empty())?;
            if let Some(args) = &args {
                let drawn = draw(name, args, folder);
                let text = detail(facts, &drawn.body, &drawn.rest);
                (drawn.tool_name, drawn.tool_input, text)
            } else {
                facts.push(shown(&approval.raw_args).into_owned());
                (tool_title(name), JsonObject::new(), facts.join("\n\n"))
            }
        }
        _ => return None,
    };
    Some(finish(approval, offered, (tool_name, tool_input, detail)))
}

fn finish(
    approval: &Approval,
    offered: &Choices,
    (tool_name, tool_input, detail): (String, JsonObject, String),
) -> Card {
    Card {
        tool_name,
        tool_input,
        detail: Some(detail),
        project_grant: offered
            .always
            .as_ref()
            .and_then(|(_, preview)| rule(approval, preview.as_deref())),
        controls: if offered.deny_takes_note {
            hook::controls(true)
        } else {
            json!(["reply", "interrupt"])
        },
    }
}
