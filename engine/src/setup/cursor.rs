//! `nomo setup cursor-install`: wire Nomo into Cursor (the desktop app's agent AND the `cursor-agent` CLI).
//! The port of plugin/scripts/cursor-install.mjs (NOM-340), same flags, same lines, same refusals.
//!
//!   nomo setup cursor-install               install / refresh
//!   nomo setup cursor-install --uninstall   remove exactly what install wrote
//!   nomo setup cursor-install --force       also overwrite a same-named skill we did not write
//!   nomo setup cursor-install --approvals on    install, plus phone approvals for shell commands
//!   nomo setup cursor-install --approvals off   remove only the phone-approvals entry
//!                                               (not wired yet: install, approvals off)
//!
//! PHONE APPROVALS (NOM-289, opt-in, OFF by default). `--approvals on` appends ONE `beforeShellExecution`
//! entry running `cursor-approve` (timeout 86400 s, `failClosed: true`): each shell command waits for the
//! phone. Cursor reads only `deny` and `ask` from that hook, never `allow`, and runs the hook BEFORE its own
//! check, so a phone Allow runs the command only in Cursor's Run Everything mode; anything without a phone
//! answer is `ask`, and `failClosed` turns a crash into a block, never a silent run. A plain re-install (an
//! update) keeps the entry when it is there and never adds it; `--uninstall` removes it with the rest.
//!
//! WHY A MERGE INTO hooks.json AND NOT A CURSOR PLUGIN: the user-level `hooks.json` is the one hook source
//! documented for Cursor itself and the one the CLI reads. Nomo's entries go there, next to whatever is
//! already in the file, which is NOT ours (see jsonfile.rs for the file rules):
//! - an entry is ours only if it is on an event we register AND its `command` is one of our lines
//!   (`installer_lines.rs`, any checkout path, either shape) AND it has no key we do not write;
//! - `"version": 1` is added only when the key is missing; append only if absent; uninstall removes only
//!   ours and drops an event only when removing ours is what emptied it.
//!
//! The hook command names THIS plugin folder by absolute path: safe to persist because it is `~/.nomo/plugin`
//! (a folder the user owns that never moves on update), never a host's version-pinned plugin cache.

use std::fs;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::jsonfile::{self, Failure, Policy};
use super::out::Out;
use crate::agents::cursor_approval::APPROVAL_TIMEOUT_S;
use crate::agents::installer_lines::{Line, cursor_command, cursor_entry};
use crate::base::paths::{cursor_home, process_env};

const MARK: &str = "nomo-cursor-install";

/// The events Nomo observes. None is a tool/shell/MCP/file permission gate. `beforeSubmitPrompt` is the one
/// event whose hook OUTPUT Cursor honours (`continue: false` blocks the prompt); ours prints nothing, so it
/// never does, but Cursor waits for it (see [`TIMEOUT`]).
///   both surfaces: sessionStart, beforeSubmitPrompt, postToolUse, afterShellExecution, afterFileEdit, stop
///   app-only extras: postToolUseFailure (keep-alive through failing tools), sessionEnd (clean end)
pub const EVENTS: [&str; 8] = [
    "sessionStart",
    "beforeSubmitPrompt",
    "postToolUse",
    "postToolUseFailure",
    "afterShellExecution",
    "afterFileEdit",
    "stop",
    "sessionEnd",
];
/// Seconds: one awaited 2 s POST plus, on a chat's first prompt, a few `ps` calls; only Cursor's ceiling.
const TIMEOUT: u32 = 10;
/// The opt-in phone gate's event (NOM-289).
const APPROVE_EVENT: &str = "beforeShellExecution";

/// "on" | "off" | keep whatever is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Approvals {
    Keep,
    On,
    Off,
}

struct Leg {
    out: Out,
    root: String,
    dir: String,
    hooks: String,
    command: String,
    approve_command: String,
}

impl Leg {
    fn fail(&self, msg: &str) -> i32 {
        self.out.err(&format!("cursor-install: {msg}"));
        1
    }
    fn say(&self, line: &str) {
        self.out.say(&format!("cursor-install: {line}"));
    }

    /// Is this entry on `event` one of our status lines (`isOurs`)?
    fn is_ours(event: &str, entry: &Value) -> bool {
        EVENTS.contains(&event) && cursor_entry(entry) == Some(Line::Status)
    }
    /// … or our phone-gate line (`isOurApprove`)?
    fn is_our_approve(event: &str, entry: &Value) -> bool {
        event == APPROVE_EVENT && cursor_entry(entry) == Some(Line::Approve)
    }
}

fn policy() -> Policy {
    Policy {
        missing: || json!({ "version": 1, "hooks": {} }),
        dangling: "fix or remove the link, nothing was changed",
        hard_links: Some("edit it by hand or remove the extra link, nothing was changed"),
        check_writable: true,
        blank_is_empty: false,
        jsonc: false,
        new_file_mode: None,
        create_parent: false,
        attempts: 5,
        validate: |path, doc| match doc.get("hooks") {
            None => Ok(()),
            Some(Value::Object(hooks)) => hooks.iter().try_for_each(|(event, entries)| {
                if entries.is_array() {
                    Ok(())
                } else {
                    Err(format!(
                        "{path}: hooks.{event} is not an array — nothing was changed"
                    ))
                }
            }),
            Some(_) => Err(format!(
                "{path}: \"hooks\" is not an object — nothing was changed"
            )),
        },
        pause_env: Some("NOMO_CURSOR_INSTALL_TEST_PAUSE_MS"),
        gate_env: Some("NOMO_CURSOR_INSTALL_TEST_GATE"),
    }
}

/// The `hooks` object of a document [`policy`] accepted, created when missing.
fn hooks_mut(doc: &mut Value) -> Result<&mut Map<String, Value>, String> {
    let obj = doc
        .as_object_mut()
        .ok_or_else(|| "not a JSON object".to_owned())?;
    if !obj.contains_key("hooks") {
        obj.insert("hooks".to_owned(), Value::Object(Map::new()));
    }
    obj.get_mut("hooks")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "\"hooks\" is not an object".to_owned())
}

fn command_of(entry: &Value) -> Option<&str> {
    entry.get("command").and_then(Value::as_str)
}

impl Leg {
    fn merge_install(&self, doc: &mut Value, approvals: Approvals) -> Result<(), String> {
        if let Some(obj) = doc.as_object_mut()
            && !obj.contains_key("version")
        {
            obj.insert("version".to_owned(), json!(1));
        }
        let hooks = hooks_mut(doc)?;
        // An entry of ours from another checkout path or in the other shape goes, and so does every copy of
        // today's after the first: two lines fire every event twice (NOM-247). The key stays where it is.
        for (event, list) in hooks.iter_mut() {
            let Some(items) = list.as_array_mut() else {
                continue;
            };
            let mut first = true;
            items.retain(|e| {
                if !Self::is_ours(event, e) {
                    return true;
                }
                if command_of(e) != Some(self.command.as_str()) || !first {
                    return false;
                }
                first = false;
                true
            });
        }
        for event in EVENTS {
            let list = hooks
                .entry(event.to_owned())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(items) = list.as_array_mut()
                && !items
                    .iter()
                    .any(|e| command_of(e) == Some(self.command.as_str()))
            {
                items.push(json!({ "command": self.command, "timeout": TIMEOUT }));
            }
        }
        // An update keeps the phone gate exactly as the user left it.
        let on = match approvals {
            Approvals::Keep => hooks
                .get(APPROVE_EVENT)
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().any(|e| Self::is_our_approve(APPROVE_EVENT, e))),
            Approvals::On => true,
            Approvals::Off => false,
        };
        self.merge_approvals(doc, on)
    }

    /// The phone gate on (one entry, today's command; the first current one kept as the user tuned it) or off
    /// (every one of ours gone, and the event key too when removing ours is what emptied it).
    fn merge_approvals(&self, doc: &mut Value, on: bool) -> Result<(), String> {
        if !on && doc.get("hooks").and_then(Value::as_object).is_none() {
            return Ok(());
        }
        let hooks = hooks_mut(doc)?;
        if let Some(items) = hooks.get_mut(APPROVE_EVENT).and_then(Value::as_array_mut) {
            let had = items.len();
            let mut first = true;
            items.retain(|e| {
                if !Self::is_our_approve(APPROVE_EVENT, e) {
                    return true;
                }
                if !on || command_of(e) != Some(self.approve_command.as_str()) || !first {
                    return false;
                }
                first = false;
                true
            });
            if items.is_empty() && had > 0 && !on {
                crate::base::json::remove_key(hooks, APPROVE_EVENT);
            }
        }
        if on {
            let list = hooks
                .entry(APPROVE_EVENT.to_owned())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(items) = list.as_array_mut()
                && !items
                    .iter()
                    .any(|e| command_of(e) == Some(self.approve_command.as_str()))
            {
                items.push(json!({
                    "command": self.approve_command,
                    "timeout": APPROVAL_TIMEOUT_S,
                    "failClosed": true,
                }));
            }
        }
        Ok(())
    }

    fn merge_uninstall(doc: &mut Value) {
        let Some(hooks) = doc
            .as_object_mut()
            .and_then(|o| o.get_mut("hooks"))
            .and_then(Value::as_object_mut)
        else {
            return;
        };
        let mut emptied = Vec::new();
        for (event, list) in hooks.iter_mut() {
            let Some(items) = list.as_array_mut() else {
                continue;
            };
            let had = items.len();
            items.retain(|e| !Self::is_ours(event, e) && !Self::is_our_approve(event, e));
            // Nothing of ours here: not even an empty array is touched. Removing OURS emptied it: it goes.
            if items.len() != had && items.is_empty() {
                emptied.push(event.clone());
            }
        }
        for event in emptied {
            crate::base::json::remove_key(hooks, &event);
        }
    }

    /// Is Nomo already wired into hooks.json (a status entry of ours, any checkout)? A file that cannot be
    /// read or parsed counts as no: the full install then refuses it with the reason.
    fn wired(&self) -> bool {
        let Some(doc) = fs::read_to_string(&self.hooks)
            .ok()
            .and_then(|t| crate::base::json::parse_object(&t))
        else {
            return false;
        };
        doc.get("hooks")
            .and_then(Value::as_object)
            .is_some_and(|hooks| {
                hooks.iter().any(|(event, list)| {
                    list.as_array()
                        .is_some_and(|items| items.iter().any(|e| Self::is_ours(event, e)))
                })
            })
    }
}

// ── skills (/nomo-pair, /nomo-unpair, /nomo-status, /nomo-reset) ─────────────────────────────────
//
// Skills, not `commands/*.md`: Cursor is migrating slash commands to skills, documents
// `~/.cursor/skills/<name>/SKILL.md` as the user-level location, and the CLI's `/` menu lists skills.

impl Leg {
    fn skills_src(&self) -> String {
        format!("{}/cursor-skills", self.root)
    }
    fn skill_names(&self) -> Vec<String> {
        let src = self.skills_src();
        let mut names = super::dir_names(&src);
        names.retain(|n| Path::new(&format!("{src}/{n}/SKILL.md")).exists());
        names
    }
    fn skill_dest(&self, name: &str) -> String {
        format!("{}/skills/{name}/SKILL.md", self.dir)
    }

    /// Every refusal the skills can cause, with NOTHING written: a same-named skill we did not write, or a
    /// place we cannot write to. Returns the names to install.
    fn claim_skills(&self, force: bool) -> Result<Vec<String>, String> {
        let names = self.skill_names();
        if names.is_empty() {
            return Err(format!("no skills found in {}", self.skills_src()));
        }
        for name in &names {
            let dest = self.skill_dest(name);
            if Path::new(&dest).exists() && !wrote_it(&dest) && !force {
                return Err(format!(
                    "{dest} already exists and was not written by this script — move it aside, or re-run with --force"
                ));
            }
            // The file itself if it exists, else the nearest folder that does (the rest gets created).
            let mut at = Path::new(&dest);
            while !at.exists() {
                match at.parent() {
                    Some(p) => at = p,
                    None => break,
                }
            }
            if !jsonfile::writable(at) {
                return Err(format!(
                    "{} is not writable — cannot install the /{name} skill, nothing was changed",
                    at.display()
                ));
            }
        }
        Ok(names)
    }

    fn write_skills(&self, names: &[String]) -> std::io::Result<()> {
        for name in names {
            let dest = self.skill_dest(name);
            let body = fs::read_to_string(format!("{}/{name}/SKILL.md", self.skills_src()))?
                .replace("__NOMO_ROOT__", &self.root);
            if let Some(dir) = Path::new(&dest).parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(&dest, format!("{}\n\n<!-- {MARK} -->\n", body.trim_end()))?;
        }
        Ok(())
    }

    fn uninstall_skills(&self) -> std::io::Result<Vec<String>> {
        let dir = format!("{}/skills", self.dir);
        let mut removed = Vec::new();
        for name in super::dir_names(&dir) {
            let dest = self.skill_dest(&name);
            if !name.starts_with("nomo-") || !wrote_it(&dest) {
                continue;
            }
            fs::remove_file(&dest)?;
            // The user put something else in it: it stays.
            let _ = fs::remove_dir(format!("{dir}/{name}"));
            removed.push(name);
        }
        Ok(removed)
    }
}

fn wrote_it(path: &str) -> bool {
    super::read_text(path).is_some_and(|t| t.contains(MARK))
}

/// `nomo setup cursor-install <args>` for the plugin folder `root`.
pub fn main(out: Out, root: &str, args: &[String]) -> i32 {
    let dir = cursor_home(&process_env);
    let leg = Leg {
        out,
        root: root.to_owned(),
        hooks: format!("{dir}/hooks.json"),
        dir,
        command: cursor_command(root, "cursor-status"),
        approve_command: cursor_command(root, "cursor-approve"),
    };
    let mut uninstall = false;
    let mut force = false;
    let mut approvals = Approvals::Keep;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => {
                out.say(
                    "usage: nomo setup cursor-install [--uninstall] [--force] [--approvals on|off]",
                );
                return 0;
            }
            "--approvals" => {
                approvals = match it.next().map(String::as_str) {
                    Some("on") => Approvals::On,
                    Some("off") => Approvals::Off,
                    _ => return leg.fail("--approvals takes on or off"),
                };
            }
            "--uninstall" => uninstall = true,
            "--force" => force = true,
            other => return leg.fail(&format!("unknown argument: {other}")),
        }
    }
    if uninstall && approvals != Approvals::Keep {
        return leg.fail("--approvals cannot be combined with --uninstall");
    }
    // `--approvals off` on a wired Cursor edits hooks.json only: no preflight, no skills. On a Cursor without
    // Nomo it means "Cursor support, no phone approvals": a normal install with approvals off.
    let off_only = approvals == Approvals::Off && leg.wired();
    if !uninstall
        && !off_only
        && let Some(code) = leg.preflight()
    {
        return code;
    }
    match leg.run(uninstall, off_only, force, approvals) {
        Ok(()) => 0,
        Err(Failure::Refused(msg)) => leg.fail(&msg),
        Err(Failure::Unexpected(msg)) => leg.fail(&format!("could not finish — {msg}")),
    }
}

impl Leg {
    fn preflight(&self) -> Option<i32> {
        let root = &self.root;
        // The root is written inside single quotes in the hook command and inside DOUBLE quotes in every skill
        // (`NOMOR="<root>"`), where `$(…)`, backticks, `"` and `\` would run, expand or break out.
        if root.contains(['\'', '"', '$', '\\', '`']) {
            return Some(self.fail(&format!(
                "the plugin path contains one of ' \" $ \\ ` and cannot be written safely into a hook command: {root}\ncursor-install: move the checkout to a path without those characters and re-run — nothing was changed"
            )));
        }
        let run = format!("{root}/scripts/run.sh");
        let bundle = format!("{root}/dist/cursor-status.mjs");
        if !Path::new(&bundle).exists() {
            return Some(self.fail(&format!(
                "{bundle} is missing — run 'bun build.ts' from the repo root first"
            )));
        }
        if !Path::new(&run).exists() {
            return Some(self.fail(&format!(
                "{run} is missing — this does not look like a nomo plugin directory"
            )));
        }
        if !Path::new(&self.dir).exists() {
            return Some(self.fail(&format!(
                "{} does not exist — open Cursor (or run cursor-agent) once, or set CURSOR_CONFIG_DIR",
                self.dir
            )));
        }
        None
    }

    fn run(
        &self,
        uninstall: bool,
        off_only: bool,
        force: bool,
        approvals: Approvals,
    ) -> Result<(), Failure> {
        let policy = policy();
        let hooks = &self.hooks;
        // A hooks.json that is not there (a dangling symlink included) has nothing of ours to remove.
        let present = Path::new(hooks).exists();
        if uninstall {
            let changed = present
                && jsonfile::update(hooks, &policy, |doc| {
                    Self::merge_uninstall(doc);
                    Ok(())
                })?
                .wrote;
            let removed = self.uninstall_skills()?;
            self.say(&format!(
                "hooks    -> {}",
                if changed {
                    format!("removed Nomo's entries from {hooks}")
                } else {
                    "no Nomo entries found".to_owned()
                }
            ));
            self.say(&format!(
                "skills   -> {}",
                if removed.is_empty() {
                    "none found".to_owned()
                } else {
                    let names: Vec<String> = removed.iter().map(|n| format!("/{n}")).collect();
                    format!("removed {}", names.join(" "))
                }
            ));
            self.say("pairing is untouched (it is shared with your other agents) — run /nomo-unpair there to drop it.");
        } else if off_only {
            let changed = present
                && jsonfile::update(hooks, &policy, |doc| self.merge_approvals(doc, false))?.wrote;
            self.say(&format!(
                "approvals -> off{}",
                if changed {
                    format!(" (removed from {hooks})")
                } else {
                    " (already off)".to_owned()
                }
            ));
            self.say("            Cursor asks on this computer as before; sessions still show on your phone.");
            if changed {
                self.say("restart Cursor (and any open cursor-agent) so it re-reads hooks.json.");
            }
        } else {
            // Every refusal happens before the first write: claim_skills only CHECKS, hooks.json is then the
            // first thing written (jsonfile does all of its own refusing first), and only then the skills.
            let names = self.claim_skills(force).map_err(Failure::Refused)?;
            let changed =
                jsonfile::update(hooks, &policy, |doc| self.merge_install(doc, approvals))?.wrote;
            self.write_skills(&names)?;
            self.say(&format!(
                "hooks    -> {hooks}{}",
                if changed { "" } else { " (already up to date)" }
            ));
            self.say(&format!(
                "            {} events run {}/dist/cursor-status.mjs",
                EVENTS.len(),
                self.root
            ));
            self.say(&format!(
                "skills   -> {}",
                names
                    .iter()
                    .map(|n| format!("/{n}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
            self.say(&format!("            in {}/skills/", self.dir));
            if approvals == Approvals::On {
                // The requirement, stated by the switch itself: Cursor ignores a hook's allow.
                self.say(
                    "approvals -> on: each shell command waits for Allow or Deny on your phone.",
                );
                self.say("            Set Cursor to Run Everything, or Cursor asks again after your phone's Allow.");
                self.say(
                    "            No answer from your phone: Cursor asks on this computer instead.",
                );
                self.say("            Turn off: bunx nomo-ai --cursor --approvals off — docs.nomo.gg/sessions/cursor");
            }
            self.say("restart Cursor (and any open cursor-agent) so it re-reads hooks.json.");
            self.say(
                "then run /nomo-status — or /nomo-pair if this computer has never been paired.",
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leg(root: &str) -> Leg {
        Leg {
            out: Out::default(),
            root: root.to_owned(),
            dir: String::new(),
            hooks: String::new(),
            command: cursor_command(root, "cursor-status"),
            approve_command: cursor_command(root, "cursor-approve"),
        }
    }
    /// Today's entry for `root`.
    fn ours(root: &str) -> Value {
        json!({ "command": cursor_command(root, "cursor-status"), "timeout": TIMEOUT })
    }
    /// 2.5.4's line: still ours (NOM-245).
    fn old(root: &str) -> String {
        format!("'{root}/scripts/run.sh' '{root}/dist/cursor-status.mjs'")
    }
    /// Today's line as 2.5.5 builds wrote it before NOM-250 (no stamp test): still ours.
    fn unstamped(root: &str) -> String {
        cursor_command(root, "cursor-status").replacen(
            &format!(" [ \"$HOME/.config/cc-status/engine-ok\"'{root}/bin/'\"$NOMOB\" -nt '{root}/bin/'\"$NOMOB\" ] &&"),
            "",
            1,
        )
    }

    /// Look-alikes are not ours and survive install AND uninstall in place; the genuine article from another
    /// checkout, in any of its shapes, is replaced (ported from cursor-install.test.ts with the installer).
    #[test]
    fn look_alike_entries_survive_and_our_older_lines_are_replaced() {
        let r = "/n/plugin";
        let elsewhere = ours("/elsewhere/plugin");
        let mixed_roots = cursor_command("/a/plugin", "cursor-status").replacen(
            "'/a/plugin/scripts",
            "'/b/plugin/scripts",
            1,
        );
        let other_stamp = cursor_command("/a/plugin", "cursor-status").replacen(
            "engine-ok\"'/a/plugin/",
            "engine-ok\"'/b/plugin/",
            1,
        );
        assert!(!unstamped("/old/plugin").contains("engine-ok"));
        let lookalikes = json!({
            // Our bundle name, but the two paths do not share a root.
            "stop": [{ "command": "'/a/scripts/run.sh' '/b/dist/cursor-status.mjs'", "timeout": 10 }],
            // Our exact shape plus keys of somebody's own.
            "postToolUse": [{ "command": elsewhere["command"], "timeout": 10, "matcher": "Shell", "failClosed": true }],
            // Our exact shape on an event we never register.
            "preCompact": [elsewhere],
            // The genuine article from another checkout: replaced.
            "sessionEnd": [ours("/old/plugin"), { "command": "./theirs.sh" }],
            // 2.5.4's genuine article: replaced too, never doubled.
            "sessionStart": [{ "command": old("/old/plugin"), "timeout": 10 }],
            // The new shape with mixed roots: not ours.
            "afterFileEdit": [{ "command": mixed_roots, "timeout": 10 }],
            // A 2.5.5 build's line from before NOM-250: genuine, replaced.
            "beforeSubmitPrompt": [{ "command": unstamped("/old/plugin"), "timeout": 10 }],
            // The stamp test naming another root than the binary: not ours.
            "postToolUseFailure": [{ "command": other_stamp, "timeout": 10 }],
        });
        let mut doc = json!({ "version": 1, "hooks": lookalikes });
        assert!(leg(r).merge_install(&mut doc, Approvals::Keep).is_ok());
        let h = &doc["hooks"];
        let me = ours(r);
        assert_eq!(h["stop"], json!([lookalikes["stop"][0], me]));
        assert_eq!(h["postToolUse"], json!([lookalikes["postToolUse"][0], me]));
        assert_eq!(h["preCompact"], lookalikes["preCompact"]);
        assert_eq!(h["sessionEnd"], json!([{ "command": "./theirs.sh" }, me]));
        assert_eq!(h["sessionStart"], json!([me]));
        assert_eq!(
            h["afterFileEdit"],
            json!([lookalikes["afterFileEdit"][0], me])
        );
        assert_eq!(h["beforeSubmitPrompt"], json!([me]));
        assert_eq!(
            h["postToolUseFailure"],
            json!([lookalikes["postToolUseFailure"][0], me])
        );
        let keys = |v: &Value| -> Vec<String> {
            v.as_object()
                .map_or_else(Vec::new, |o| o.keys().cloned().collect())
        };
        let mut have = keys(h);
        have.truncate(8);
        assert_eq!(have, keys(&lookalikes), "nothing re-ordered");

        Leg::merge_uninstall(&mut doc);
        assert_eq!(
            doc["hooks"],
            json!({
                "stop": lookalikes["stop"], "postToolUse": lookalikes["postToolUse"], "preCompact": lookalikes["preCompact"],
                "sessionEnd": [{ "command": "./theirs.sh" }], "afterFileEdit": lookalikes["afterFileEdit"],
                "postToolUseFailure": lookalikes["postToolUseFailure"],
            })
        );
    }

    /// NOM-247: 2.5.4's line beside today's, today's twice (the first one tuned), 2.5.4's twice: the first of
    /// today's stays where it was, every other Nomo line goes, an event left with only 2.5.4's gets today's.
    #[test]
    fn a_doubled_install_keeps_exactly_one_line_per_event() {
        let r = "/n/plugin";
        let me = ours(r);
        let tuned = json!({ "command": cursor_command(r, "cursor-status"), "timeout": 30 });
        let older = json!({ "command": old(r), "timeout": 10 });
        let theirs = json!({ "command": "./theirs.sh" });
        let shapes = [
            json!([me, theirs, older]),
            json!([tuned, me]),
            json!([older, theirs, older]),
        ];
        let want = [json!([me, theirs]), json!([tuned]), json!([theirs, me])];
        let hooks: Map<String, Value> = EVENTS
            .iter()
            .zip(shapes.iter().cycle())
            .map(|(e, list)| ((*e).to_owned(), list.clone()))
            .collect();
        let mut doc = json!({ "version": 1, "hooks": hooks });
        assert!(leg(r).merge_install(&mut doc, Approvals::Keep).is_ok());
        for (event, list) in EVENTS.iter().zip(want.iter().cycle()) {
            assert_eq!(&doc["hooks"][*event], list, "{event}");
        }
    }
}
