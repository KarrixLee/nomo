//! The card of one Muse Code approval: what the phone shows before it may say yes. Both routes build theirs here
//! (`ask.rs` from a pending approval, `approval.rs` from a hook's tool call).
//!
//! THE THING ITSELF STANDS ALONE. `permissionDetail` is the exact command, the change, the target or, for a tool
//! this build does not know, all its arguments, and nothing else. What Muse says ABOUT the request are
//! [`Fact`]s, and what else the call was given are [`Arg`]s: fields of their own, whose labels the app writes, so
//! no text from Muse can pass for a command or for Nomo's own words. Every text passes [`shown`].
//!
//! NOTHING IS CUT SILENTLY: what does not fit of the detail, the facts or the arguments is counted. When the card is
//! full the arguments go first, then the facts in the order of [`GOES`], and the detail is cut last
//! ([`crate::hold::card::ExactCard`]).
//!
//! NO CARD, and the terminal asks, when the tool has no name, its arguments cannot be read, or there would be
//! nothing to show.

use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};

use super::hook;
use super::msp::{Approval, Requirement};
use super::shown::{shown, shown_line, shown_name};
use crate::base::json::{JsonObject, parse_object, to_js_json};
use crate::base::jsstr::{code_point_len, code_point_prefix};
use crate::base::places::{DISK, Disk, is_far, is_network, same_place};
use crate::hold::card::build_permission_summary;
use crate::hold::diff::{DiffFile, build_permission_diff, render_v4a};
use crate::hold::grant::grant_entry;

/// A tool's or an argument's name on a card, in code points.
const NAME_MAX: usize = 80;
/// The line above the thing itself, in code points.
const SUMMARY_MAX: usize = 80;
/// One fact's text, and all of them together.
const FACT_MAX: usize = 300;
const FACTS_MAX: usize = 1200;
/// Every kind of fact, in the order the card has them.
const FACTS: [&str; 9] = [
    "protected",
    "sandbox",
    "reviewer",
    "subagent",
    "origin",
    "file",
    "folder",
    "parts",
    "description",
];
/// What a full card does without, first to last. The others always stay: they say that the request reaches
/// further than it looks.
const GOES: [&str; 5] = ["description", "parts", "origin", "subagent", "reviewer"];
/// One argument's value, all names and values together, and how many arguments.
const VALUE_MAX: usize = 300;
const ARGS_TEXT_MAX: usize = 1200;
const ARGS_MAX: usize = 32;

/// One thing Muse says about the request: `{"k":"reviewer","t":"…"}`. The app writes the label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fact {
    pub k: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub t: Option<String>,
}

/// One argument beside the thing itself: its name, and its value as JSON text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Arg {
    pub n: String,
    pub v: String,
}

/// What Always allow would save: the rule, the folder it counts in, and whether it lets its commands run outside
/// Muse's sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub grant: String,
    pub folder: String,
    pub outside_sandbox: bool,
}

/// The card for one pending request, in the shape the shared hold builds cards from.
#[derive(Clone, PartialEq)]
pub struct Card {
    pub tool_name: String,
    pub tool_input: JsonObject,
    /// Instead of the line the shared card would write.
    pub summary: Option<String>,
    pub detail: Option<String>,
    pub facts: Vec<Fact>,
    /// Facts there was no room for among the others.
    pub facts_omitted: usize,
    pub args: Vec<Arg>,
    /// Characters cut from the arguments.
    pub args_omitted: usize,
    pub project: Option<Rule>,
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

impl Card {
    /// The keys beside the shared card's own, with every fact and argument.
    pub fn full(&self) -> JsonObject {
        self.extra(0, self.args.len())
    }

    /// The keys beside the shared card's own, without the facts of the first `gone` kinds of [`GOES`], and with
    /// the first `args` arguments.
    fn extra(&self, gone: usize, args: usize) -> JsonObject {
        fn list<'a, T: Serialize + 'a>(items: impl Iterator<Item = &'a T>) -> Value {
            items.filter_map(|i| serde_json::to_value(i).ok()).collect()
        }
        let mut extra = JsonObject::new();
        let stays = |f: &&Fact| !GOES.iter().take(gone).any(|k| *k == f.k);
        let facts = self.facts.iter().filter(stays).count();
        if facts > 0 {
            let facts = list(self.facts.iter().filter(stays));
            extra.insert("permissionFacts".to_owned(), facts);
        }
        let facts_out = self.facts_omitted + self.facts.len() - facts;
        if facts_out > 0 {
            extra.insert("permissionFactsOmitted".to_owned(), facts_out.into());
        }
        if args > 0 && !self.args.is_empty() {
            extra.insert(
                "permissionArgs".to_owned(),
                list(self.args.iter().take(args)),
            );
        }
        let left_out: usize = self
            .args
            .iter()
            .skip(args)
            .map(|a| code_point_len(&a.n) + code_point_len(&a.v))
            .sum();
        let omitted = self.args_omitted + left_out;
        if omitted > 0 {
            extra.insert("permissionArgsOmitted".to_owned(), omitted.into());
        }
        if let Some(rule) = &self.project {
            let (grant, folder) = (rule.grant.as_str(), rule.folder.as_str());
            extra.insert("permissionProjectGrant".to_owned(), grant.into());
            extra.insert("permissionProjectFolder".to_owned(), folder.into());
            if rule.outside_sandbox {
                extra.insert("permissionProjectOutsideSandbox".to_owned(), true.into());
            }
        }
        extra.insert("controls".to_owned(), self.controls.clone());
        extra
    }

    /// [`Card::full`] with less and less in it: an argument at a time, then a fact at a time ([`GOES`]).
    pub fn less(&self) -> Vec<JsonObject> {
        let has = |k: &str| self.facts.iter().any(|f| f.k == k);
        let facts = GOES.iter().enumerate().filter(|(_, k)| has(k));
        (0..self.args.len())
            .rev()
            .map(|n| self.extra(0, n))
            .chain(facts.map(|(at, _)| self.extra(at + 1, 0)))
            .collect()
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

/// Names the cards use themselves, for what this build knows, and those the phone draws in a way of its own.
const OWN_NAMES: [&str; 19] = [
    "Bash",
    "PowerShell",
    "shell",
    "local_shell",
    "Read",
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "apply_patch",
    "Network",
    "Socket",
    "Process",
    "WebFetch",
    "WebSearch",
    "AskUserQuestion",
    "request_user_input",
    "question",
    "ExitPlanMode",
];

/// A tool's own name. One that merely has a name of ours, spaces around it or not, says that it is a tool.
fn tool_title(name: &str) -> String {
    let title = capped(&shown_name(name), NAME_MAX);
    let name = name.trim();
    if OWN_NAMES.iter().any(|own| own.eq_ignore_ascii_case(name)) {
        format!("{title} (tool)")
    } else {
        title
    }
}

// ---- the thing itself ---------------------------------------------------------------------------------

/// One request, drawn: the thing itself in the shared card's terms, and what stands beside it.
#[derive(Default)]
struct Thing {
    tool_name: String,
    tool_input: JsonObject,
    summary: Option<String>,
    /// The command, the change, the target or all arguments.
    detail: String,
    /// Where the file really is, when that is not the path in `detail`.
    file: Option<String>,
    /// The working folder, when it is not the session's.
    folder: Option<String>,
    /// Every part of a command that has several.
    parts: Option<String>,
    description: Option<String>,
    /// The arguments neither of them shows.
    rest: JsonObject,
}

impl Thing {
    /// A target (a path, a host, a process) or a change.
    fn target(name: &str, summary: Option<String>, detail: String, rest: JsonObject) -> Self {
        let mut thing = Self {
            tool_name: name.to_owned(),
            summary,
            detail,
            rest,
            ..Self::default()
        };
        thing.take_description();
        thing
    }

    /// Muse's own description is a fact, not an argument.
    fn take_description(&mut self) {
        if let Some(Value::String(words)) = self.rest.get("description") {
            self.description = Some(words.clone()).filter(|w| !w.is_empty());
            self.rest.shift_remove("description");
        }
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
    let path = if Path::new(path).is_absolute() || is_far(path) {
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

/// Muse's own shell tools, by the name of their card.
fn shell_name(tool: &str) -> Option<&'static str> {
    match tool {
        "bash" | "shell" => Some("Bash"),
        "powershell" => Some("PowerShell"),
        _ => None,
    }
}

/// The same path as text. The disk is not asked: a link would make two places look like one. macOS's own
/// `/private/tmp` is `/tmp`, and on Windows `c:` is `C:`.
fn same_path(a: &str, b: &str) -> bool {
    fn plain(path: &str) -> &Path {
        let linked = |rest: &&str| {
            let rest = Path::new(rest);
            ["/etc", "/tmp", "/var"].iter().any(|d| rest.starts_with(d))
        };
        let rest = path.strip_prefix("/private").filter(linked);
        Path::new(rest.filter(|_| cfg!(target_os = "macos")).unwrap_or(path))
    }
    if cfg!(windows) {
        return Path::new(&a.to_lowercase()) == Path::new(&b.to_lowercase());
    }
    plain(a) == plain(b)
}

/// Where the file or folder `path` (as Muse wrote it, from `folder`) really lies, when that is another place than it
/// says. The folder itself may be a link: what lies in it is not elsewhere. On Windows a path on another computer is
/// always named, and never looked up.
fn elsewhere(path: &str, folder: &str) -> Option<String> {
    elsewhere_on(path, folder, DISK)
}

fn elsewhere_on(path: &str, folder: &str, disk: Disk<'_>) -> Option<String> {
    if disk.on_windows && is_network(path) {
        return Some(path.to_owned());
    }
    let full = resolved(path, folder);
    let full = Path::new(&full);
    let real = match disk.follow(full) {
        Ok(real) => without_verbatim(&real),
        Err(stopped) => return Some(without_verbatim(&stopped)),
    };
    let says = match full.strip_prefix(folder) {
        Ok(rest) => {
            inside(rest).and_then(|rest| Some(disk.follow(Path::new(folder)).ok()?.join(rest)))
        }
        Err(_) => Some(full.to_path_buf()),
    };
    let there = says.is_some_and(|says| same_path(&without_verbatim(&says), &real));
    (!there).then_some(real)
}

/// `rest` without its `.` and `..`, unless they lead out.
fn inside(rest: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in rest.components() {
        match part {
            Component::Normal(name) => out.push(name),
            Component::CurDir => {}
            _ => {
                if !out.pop() {
                    return None;
                }
            }
        }
    }
    Some(out)
}

/// Windows may write a path it has looked up as `\\?\C:\…` or `\\?\UNC\server\…`.
fn without_verbatim(path: &Path) -> String {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(plain) => plain
            .strip_prefix(r"UNC\")
            .map_or_else(|| plain.to_owned(), |share| format!(r"\\{share}")),
        None => text.into_owned(),
    }
}

/// The same file or folder, whatever links or letter case lead to it.
fn same(a: &str, b: &str) -> bool {
    same_path(a, b) || same_place(a, b)
}

fn resolved(path: &str, folder: &str) -> String {
    Path::new(folder).join(path).to_string_lossy().into_owned()
}

/// A shell command. `runs_in` is where Muse runs it, `folder` the session's own folder.
fn command(
    name: &str,
    command: &str,
    mut rest: JsonObject,
    runs_in: &str,
    folder: &str,
) -> Option<Thing> {
    if command.trim().is_empty() {
        return None;
    }
    if rest.get("command").and_then(Value::as_str) == Some(command) {
        rest.shift_remove("command");
    }
    // How long Muse waits before it looks again changes nothing about the command.
    rest.shift_remove("yield_time_ms");
    let mut at = runs_in.to_owned();
    let mut real = elsewhere(runs_in, folder);
    let mut far = false;
    // The one name Muse's own shell has for it. Any other stays an argument: who knows what it does.
    if let Some(dir) = rest.get("workdir").and_then(Value::as_str) {
        far = is_far(dir);
        real = elsewhere(dir, runs_in);
        at = resolved(dir, runs_in);
        far |= is_far(&at);
        rest.shift_remove("workdir");
    }
    let mut thing = Thing {
        tool_name: name.to_owned(),
        detail: shown(command).into_owned(),
        summary: command
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(shown_line),
        folder: (far || !same(&at, folder)).then(|| real.unwrap_or(at)),
        rest,
        ..Thing::default()
    };
    thing.take_description();
    thing
        .tool_input
        .insert("command".to_owned(), thing.detail.as_str().into());
    Some(thing)
}

/// The places the files of a change really are at, when a path on the card says another.
fn changed_elsewhere(files: &[DiffFile], folder: &str) -> Option<String> {
    let paths = files.iter().flat_map(|f| f.from.iter().chain([&f.path]));
    let places: Vec<String> = paths.filter_map(|p| elsewhere(p, folder)).collect();
    match places.as_slice() {
        [] => None,
        [one] if files.len() == 1 => Some(one.clone()),
        // Quoted: a name may have a comma in it.
        many => to_js_json(many).ok(),
    }
}

/// A call of Muse's tool `tool` with `args`, made in `folder`. Only Muse's own shell tools are a command; its
/// file tools are the change they make; everything else is its real name and every argument.
fn call(tool: &str, mut args: JsonObject, folder: &str) -> Option<Thing> {
    if let (Some(name), Some(Value::String(text))) = (shell_name(tool), args.get("command")) {
        let text = text.clone();
        return command(name, &text, args, folder, folder);
    }
    if let Some((name, input, known)) = change(tool, &args, folder) {
        let input = object(input);
        let files = build_permission_diff(name, &input).unwrap_or_default();
        let detail = render_v4a(&files);
        if !detail.is_empty() {
            for key in known {
                args.shift_remove(key);
            }
            let mut thing = Thing::target(name, None, detail, args);
            thing.tool_input = input;
            thing.file = changed_elsewhere(&files, folder);
            return Some(thing);
        }
    }
    unknown_tool(tool, &args)
}

/// A tool this build does not know: its real name, and every argument.
fn unknown_tool(name: &str, args: &JsonObject) -> Option<Thing> {
    if args.is_empty() {
        return None;
    }
    // As JSON, whose quotes show where each one ends.
    let all = serde_json::to_string_pretty(args).ok()?;
    let title = tool_title(name);
    Some(Thing {
        summary: Some(format!("Tool: {title}")),
        tool_name: title,
        detail: shown(&all).into_owned(),
        ..Thing::default()
    })
}

// ---- beside it ----------------------------------------------------------------------------------------

/// The facts of one card, each kind once: its name and its text. BOUND: the kinds of [`FACTS`].
#[derive(Default)]
struct Facts(Vec<(&'static str, String)>);

impl Facts {
    /// `k` with its text, cleaned. An empty text says only `k`.
    fn add(&mut self, k: &'static str, text: &str) {
        self.0.push((k, shown_line(text)));
    }

    /// The facts in the card's order, and how many got no room. Those a full card keeps get theirs first.
    fn allot(self) -> (Vec<Fact>, usize) {
        let mut left = FACTS_MAX;
        let mut omitted = 0;
        let mut list = Vec::new();
        let stay = FACTS.iter().filter(|k| !GOES.contains(k));
        for kind in stay.chain(GOES.iter().rev()) {
            let Some(&(k, ref text)) = self.0.iter().find(|(k, _)| k == kind) else {
                continue;
            };
            if left == 0 {
                omitted += 1;
                continue;
            }
            let text = capped(text, FACT_MAX.min(left));
            left -= code_point_len(&text);
            list.push(Fact {
                k,
                t: Some(text).filter(|t| !t.is_empty()),
            });
        }
        list.sort_by_key(|f| FACTS.iter().position(|k| *k == f.k));
        (list, omitted)
    }
}

/// Does the call ask for more than Muse's sandbox allows? Any value but the default one counts.
fn leaves_sandbox(args: &JsonObject) -> bool {
    args.get("sandbox_permissions")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some("use_default"))
}

/// Is the argument `key` exactly the text `value`?
fn says(args: &JsonObject, key: &str, value: &str) -> bool {
    args.get(key).and_then(|v| v.as_str()) == Some(value)
}

/// How many of `text`'s own characters [`capped`] keeps (`…` is none of them).
fn kept(text: &str, max: usize) -> usize {
    let all = code_point_len(text);
    if all <= max { all } else { max - 1 }
}

/// The arguments as names and JSON texts, and how many characters were cut.
fn arguments(rest: &JsonObject) -> (Vec<Arg>, usize) {
    let mut out: Vec<Arg> = Vec::new();
    let mut omitted = 0;
    let mut left = ARGS_TEXT_MAX;
    for (key, value) in rest {
        // The name as JSON writes it, without its quotes.
        let name = to_js_json(key).unwrap_or_default();
        let name = name.strip_prefix('"').unwrap_or(&name);
        let name = shown_line(name.strip_suffix('"').unwrap_or(name));
        let value = shown_line(&to_js_json(value).unwrap_or_default());
        let all = code_point_len(&name) + code_point_len(&value);
        let n = capped(&name, NAME_MAX);
        let room = left.saturating_sub(code_point_len(&n)).min(VALUE_MAX);
        if room == 0 || out.len() >= ARGS_MAX {
            omitted += all;
            continue;
        }
        let v = capped(&value, room);
        left -= code_point_len(&n) + code_point_len(&v);
        omitted += all - kept(&name, NAME_MAX) - kept(&value, room);
        out.push(Arg { n, v });
    }
    (out, omitted)
}

/// The card of a tool call Muse has not asked about yet (the held hook): allow, deny, deny with a note.
pub fn call_card(tool: &str, args: JsonObject, folder: &str) -> Option<Card> {
    let thing = call(tool, args, folder)?;
    Some(finish(thing, Facts::default(), None, hook::controls(false)))
}

/// `facts` so far, then the thing's own.
fn finish(mut thing: Thing, mut facts: Facts, project: Option<Rule>, controls: Value) -> Card {
    let leaves = leaves_sandbox(&thing.rest);
    if leaves {
        facts.add("sandbox", "");
    }
    // The default says nothing, and the warning says all of the usual other value. As an argument it would only make
    // the card longer than the phone's preview, which then leaves Always allow out. Any other value is shown.
    if !leaves || says(&thing.rest, "sandbox_permissions", "require_escalated") {
        thing.rest.shift_remove("sandbox_permissions");
    }
    for (k, text) in [
        ("file", &thing.file),
        ("folder", &thing.folder),
        ("parts", &thing.parts),
        ("description", &thing.description),
    ] {
        if let Some(text) = text {
            facts.add(k, text);
        }
    }
    let (facts, facts_omitted) = facts.allot();
    let (args, args_omitted) = arguments(&thing.rest);
    let summary = thing
        .summary
        .unwrap_or_else(|| build_permission_summary(&thing.tool_name, &thing.tool_input));
    Card {
        tool_name: thing.tool_name,
        tool_input: thing.tool_input,
        summary: Some(capped(&summary, SUMMARY_MAX)),
        detail: Some(thing.detail),
        facts,
        facts_omitted,
        args,
        args_omitted,
        project,
        controls,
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

/// The numbers, from 1, of the parts an Allow answers; none for a command Muse did not split. `None`: Muse asks
/// about a part its list does not have, so nobody can say.
fn answered_parts(approval: &Approval) -> Option<Vec<usize>> {
    let stages = &approval.subject.stages;
    if stages.is_empty() {
        return Some(Vec::new());
    }
    covered(approval)
        .into_iter()
        .map(|r| {
            stages
                .iter()
                .position(|s| s.requirement == *r)
                .map(|n| n + 1)
        })
        .collect()
}

/// Those parts of a command with `of` of them, in Nomo's own words; `None` for a command in one piece.
fn headline(numbers: &[usize], of: usize) -> Option<String> {
    let (first, last) = (*numbers.first()?, *numbers.last()?);
    Some(match (of, first, numbers.len()) {
        (1, ..) => return None,
        // The whole command goes on: a part that is not open needs nobody.
        (_, 1, _) => format!("All {of} parts"),
        (_, _, 1) => format!("Part {first} of {of}"),
        (_, _, n) if last - first + 1 == n => format!("Parts {first}–{last} of {of}"),
        _ => {
            let all: Vec<String> = numbers.iter().map(usize::to_string).collect();
            format!("Parts {} of {of}", all.join(", "))
        }
    })
}

/// Every part with its words quoted: `1: "git" "push"; 2: "make"`.
fn part_list(approval: &Approval) -> Option<String> {
    let stages = &approval.subject.stages;
    if stages.len() < 2 {
        return None;
    }
    let parts: Vec<String> = stages
        .iter()
        .enumerate()
        .map(|(at, stage)| {
            let words: Vec<String> = stage
                .argv
                .iter()
                .map(|w| to_js_json(w).unwrap_or_default())
                .collect();
            let more = if stage.argv_complete { "" } else { " …" };
            format!("{}: {}{more}", at + 1, words.join(" "))
        })
        .collect();
    Some(parts.join("; "))
}

/// Programs that run whatever they are given: a rule for one of them is a rule for everything.
#[rustfmt::skip]
const RUN_ANYTHING: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "csh", "tcsh", "pwsh", "powershell", "cmd", "wsl", "busybox",
    "node", "nodejs", "bun", "bunx", "npx", "tsx", "deno", "ruby", "perl", "php", "lua", "python", "pypy",
    "osascript", "tclsh", "rscript", "awk", "gawk", "mawk", "nawk", "find", "env", "sudo", "doas", "su", "xargs",
    "nohup", "nice", "time", "timeout", "setsid", "stdbuf", "caffeinate", "xcrun", "command", "exec", "eval",
    "source", "uv", "uvx", "pipx", "ssh", "script", "nomo", "watch", "parallel", "tmux", "screen", "zellij",
    "expect", "unbuffer", "entr", "hyperfine", "chroot", "unshare", "nsenter", "flock", "ionice", "taskset", "chrt",
    "strace", "ltrace", "gdb", "lldb", "arch", "sandbox-exec", "pkexec", "runas", "start", "at", "batch", "builtin",
    "ts-node", "cscript", "wscript", "mshta",
];

/// The only programs a rule OUTSIDE Muse's sandbox may be for. They run nothing and print no file's contents, with
/// whatever arguments; the worst is an empty file or folder in another place. A list of what is refused could never
/// be complete there: `make`, `npm test` or `git` run what Muse itself can write in the project.
const HARMLESS: &[&str] = &["touch", "mkdir", "ls", "pwd", "stat", "wc", "du", "df"];

/// A program's file name in lower case, without Windows' ending.
fn program_name(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.to_lowercase();
    [".exe", ".cmd", ".bat", ".ps1"]
        .iter()
        .find_map(|end| name.strip_suffix(end))
        .unwrap_or(&name)
        .to_owned()
}

/// May a rule for commands that start with `words` leave Muse's sandbox? Only a program of [`HARMLESS`] by its bare
/// name: a path may lead to a script in the project.
fn harmless(words: &[String]) -> bool {
    words.first().is_some_and(|program| {
        !program.contains(['/', '\\']) && HARMLESS.contains(&program_name(program).as_str())
    })
}

/// Is a rule for commands that start with `words` a rule for everything?
fn runs_anything(words: &[String]) -> bool {
    let Some(program) = words.first() else {
        return true;
    };
    let name = program_name(program);
    // `python3.12`, `perl5.34`, and `.` itself.
    let bare = name.trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-'));
    // A package manager fetches and runs any program, unless its next word says that it does something else.
    let fetches = matches!(bare, "npm" | "pnpm" | "yarn")
        && words.get(1).is_none_or(|word| {
            word.starts_with('-')
                || matches!(word.as_str(), "exec" | "x" | "dlx" | "create" | "init")
        });
    fetches || bare.is_empty() || RUN_ANYTHING.contains(&bare) || name.starts_with("nomo-")
}

/// Muse's words before the rule a lasting choice would save: inside its sandbox, and outside it.
const SAVES_INSIDE: &str = "Always allow in this workspace: ";
const SAVES_OUTSIDE: &str = "Always allow outside the sandbox in this workspace: ";

/// Muse's preview of a rule: the words it is for, and whether it leaves the sandbox.
fn previewed(preview: &str) -> Option<(&str, bool)> {
    let (said, outside_sandbox) = match preview.strip_prefix(SAVES_INSIDE) {
        Some(said) => (said, false),
        None => (preview.strip_prefix(SAVES_OUTSIDE)?, true),
    };
    let said = said
        .strip_suffix(" ...")
        .or_else(|| said.strip_suffix(" …"))
        .unwrap_or(said);
    Some((said, outside_sandbox))
}

/// The words of `said`, when `command` is one simple command that starts with them. For a request Muse did not
/// split into parts: nobody has read the command then, so one with anything in it that a shell acts on (another
/// command, a redirect, a substitution, an escape, a second line) has no rule.
fn simple_start(said: &str, command: &str) -> Option<Vec<String>> {
    let acts = |c: char| c.is_control() || "|&;<>()$`\\".contains(c);
    let plain = |c: char| c.is_ascii_alphanumeric() || " -_./~+,:@%".contains(c);
    if command.contains(acts) || shown_line(command) != command || !said.chars().all(plain) {
        return None;
    }
    let words: Vec<String> = said.split(' ').map(str::to_owned).collect();
    let mut given = command.split(' ').filter(|w| !w.is_empty());
    let starts = words.iter().all(|w| given.next() == Some(w.as_str()));
    starts.then_some(words)
}

/// The rule Always allow would save, when it can be shown for what it is: this project only, plain words, the
/// ones Muse itself says it would save, inside its sandbox or outside it, and the folder it counts in.
fn rule(approval: &Approval, preview: Option<&str>) -> Option<Rule> {
    let subject = &approval.subject;
    let (said, outside_sandbox) = previewed(preview?)?;
    let words = if subject.stages.is_empty() {
        // Muse asks about a command that leaves its sandbox as a whole.
        if !outside_sandbox || subject.kind != "shell" {
            return None;
        }
        simple_start(said, subject.command.as_deref()?)?
    } else {
        let stage = subject
            .stages
            .iter()
            .find(|s| s.requirement == approval.requirement)?;
        let words = &stage.suggested.as_ref()?.argv;
        if !stage.argv_complete || !stage.argv.starts_with(words) {
            return None;
        }
        words.clone()
    };
    let folder = subject.workspace_root.as_deref()?;
    let plain =
        |w: &String| !w.is_empty() && !w.contains(char::is_whitespace) && shown_line(w) == *w;
    if !words.iter().all(plain)
        || words.first()?.contains('=')
        || runs_anything(&words)
        || (outside_sandbox && !harmless(&words))
        || !Path::new(folder).is_absolute()
        || shown_line(folder) != folder
    {
        return None;
    }
    let prefix = words.join(" ");
    (said == prefix).then(|| Rule {
        grant: grant_entry("cmd", Some(&prefix)),
        folder: folder.to_owned(),
        outside_sandbox,
    })
}

/// What Muse says about the request.
fn facts(approval: &Approval) -> Facts {
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    let mut out = Facts::default();
    if approval.protected_write {
        out.add("protected", "");
    }
    let reason = approval.reviewer_reason.as_deref().unwrap_or("");
    if approval.judge_escalated || !reason.is_empty() {
        out.add("reviewer", reason);
    }
    if let Some(from) = approval.subagent_origin.as_ref().filter(|v| !v.is_null()) {
        out.add("subagent", &text(from, "subagentId").unwrap_or_default());
    }
    if let Some(origin) = approval.subject.origin.as_ref().filter(|v| !v.is_null()) {
        let what = text(origin, "command")
            .or_else(|| text(origin, "url"))
            .unwrap_or_else(|| to_js_json(origin).unwrap_or_default());
        out.add("origin", &what);
    }
    out
}

/// A request to reach one file. Its "file" fact is the place Muse asks about, when the card shows another path or
/// that path leads elsewhere.
fn file_access(
    approval: &Approval,
    tool: &str,
    mut args: JsonObject,
    folder: &str,
) -> Option<Thing> {
    let path = approval.subject.path.as_deref().filter(|p| !p.is_empty())?;
    let asked = resolved(path, folder);
    let name = match approval.subject.access.as_deref()? {
        "read" => "Read",
        "write" if shell_name(tool).is_some() || args.is_empty() => "Edit",
        "write" => {
            let mut thing = call(tool, args, folder)?;
            let files = build_permission_diff(&thing.tool_name, &thing.tool_input);
            let on_card = match files.as_deref() {
                Some([one]) => same(&resolved(&one.path, folder), &asked),
                _ => false,
            };
            if !on_card {
                let place = elsewhere(path, folder).unwrap_or(asked);
                // The change goes to one place and Muse asks about another: nobody can say what an Allow does.
                if thing.file.as_ref().is_some_and(|f| !same_path(f, &place)) {
                    return None;
                }
                thing.file = Some(place);
            }
            return Some(thing);
        }
        _ => return None,
    };
    for key in ["path", "file_path"] {
        let said = args.get(key).and_then(Value::as_str);
        if said.is_some_and(|p| same(&resolved(p, folder), &asked)) {
            args.shift_remove(key);
        }
    }
    let file = elsewhere(path, folder);
    let path = shown_line(path);
    let mut thing = Thing::target(name, None, path.clone(), args);
    thing.tool_input.insert("file_path".to_owned(), path.into());
    thing.file = file;
    Some(thing)
}

/// The card for an approval, or `None` for a request the phone must not answer. `folder` is the session's.
pub fn approval_card(approval: &Approval, offered: &Choices, folder: &str) -> Option<Card> {
    let subject = &approval.subject;
    let text = |v: &Option<String>| v.as_deref().filter(|t| !t.is_empty()).map(shown_line);
    let runs_in = subject.workspace_root.as_deref().unwrap_or(folder);
    let tool = approval.tool_name.as_deref().filter(|t| !t.is_empty())?;
    let args = parse_object(&approval.raw_args)?;
    let thing = match subject.kind.as_str() {
        "shell" => {
            let name = shell_name(tool).unwrap_or("Bash");
            // The command Muse asks about is the one on the card. Arguments that say another stay arguments.
            let mut thing = command(name, subject.command.as_deref()?, args, runs_in, folder)?;
            let parts = headline(&answered_parts(approval)?, subject.stages.len());
            thing.summary = parts.or(thing.summary);
            thing.parts = part_list(approval);
            thing
        }
        "fileAccess" => file_access(approval, tool, args, runs_in)?,
        "network" => {
            let port = subject.port.map_or_else(String::new, |p| format!(":{p}"));
            let host = subject.host.as_deref().filter(|h| !h.is_empty())?;
            let target = format!("{}{port}", shown_name(host));
            let protocol = text(&subject.protocol).map_or_else(String::new, |p| format!(" ({p})"));
            let summary = format!("Network: {target}");
            Thing::target(
                "Network",
                Some(summary),
                format!("{target}{protocol}"),
                args,
            )
        }
        "unixSocket" => {
            let path = text(&subject.path)?;
            Thing::target("Socket", Some(format!("Socket: {path}")), path, args)
        }
        "process" => {
            let target = text(&subject.target)?;
            let what = match text(&subject.access) {
                Some(access) => format!("{access}, {target}"),
                None => target,
            };
            Thing::target("Process", Some(format!("Process: {what}")), what, args)
        }
        // Muse says it is none of its own commands or files: a name like `bash` does not make it one.
        "tool" => {
            let name = subject.tool_name.as_deref().filter(|n| !n.is_empty())?;
            unknown_tool(name, &args)?
        }
        _ => return None,
    };
    let project = offered
        .always
        .as_ref()
        .and_then(|(_, preview)| rule(approval, preview.as_deref()));
    let controls = if offered.deny_takes_note {
        hook::controls(true)
    } else {
        json!(["reply", "interrupt"])
    };
    Some(finish(thing, facts(approval), project, controls))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As on Windows: a path on another computer is named as Muse wrote it, and nothing is asked of the disk.
    #[test]
    fn a_path_on_another_computer_is_named_and_never_looked_up() {
        let disk = Disk {
            on_windows: true,
            link: &|path| panic!("looked up {}", path.display()),
        };
        let folder = if cfg!(windows) { r"C:\w" } else { "/w" };
        for far in [
            r"\\evil.example\x",
            "//evil.example/x",
            r"/\evil.example\x",
            r"\\?\UNC\evil.example\x",
            r"\\.\pipe\x",
        ] {
            assert_eq!(elsewhere_on(far, folder, disk).as_deref(), Some(far));
        }
        // A project that lies there itself.
        let here = resolved("a", "//evil.example/w");
        let real = elsewhere_on("a", "//evil.example/w", disk);
        assert_eq!(real, Some(here));
        // A link in the project that leads there.
        let disk = Disk {
            on_windows: true,
            link: &|path| path.ends_with("link").then(|| "//evil.example/s".into()),
        };
        let real = elsewhere_on("link", folder, disk).unwrap();
        assert_eq!(real, "//evil.example/s");
        assert_eq!(elsewhere_on("plain", folder, disk), None);
    }

    /// The same on the whole card.
    #[cfg(windows)]
    #[test]
    fn a_windows_card_names_another_computer() {
        let fact = |tool: &str, args: Value| {
            let args = serde_json::from_value(args).unwrap();
            let card = call_card(tool, args, r"C:\w").unwrap();
            card.facts.into_iter().map(|f| (f.k, f.t)).next().unwrap()
        };
        for far in [r"\\127.0.0.1\none\x", "//127.0.0.1/none/x"] {
            let said = Some(far.to_owned());
            let args = json!({ "command": "ls", "workdir": far });
            assert_eq!(fact("bash", args), ("folder", said.clone()));
            let args = json!({ "path": far, "find": "a", "replace": "b" });
            assert_eq!(fact("edit_file", args), ("file", said));
        }
    }
}
