//! `nomo setup antigravity-install`: wire Nomo into Google Antigravity (desktop app/IDE AND the `agy` CLI).
//! The port of plugin/scripts/antigravity-install.mjs (NOM-340), same flags, lines and refusals.
//!
//!   nomo setup antigravity-install              install / refresh
//!   nomo setup antigravity-install --uninstall  remove exactly what install wrote
//!   add --verbose for the technical lines
//!
//! Antigravity reads ONE global hooks file, ~/.gemini/config/hooks.json, whose top level is a set of NAMED
//! hook blocks. Nomo owns exactly one, "nomo": install rewrites it wholesale, uninstall deletes it, every
//! other block is left as it was. Never ~/.gemini/antigravity-cli/ (runtime data, not read for hooks).
//!
//! The status events run plugin/scripts/antigravity-hook.sh, which prints `{}` before doing anything.
//! `PreToolUse` (phone approvals) runs plugin/scripts/antigravity-approve.sh, ONLY for the tools in
//! [`APPROVAL_MATCHER`]. `PreToolUse` is FAIL-CLOSED (`{}`, a crash or a timeout BLOCK the tool), so that
//! wrapper always prints a valid decision, and every command answers its fallback itself when the script is
//! gone (see [`guarded`]).
//!
//! SHAPES (a wrong one invalidates the WHOLE file): non-tool events take a FLAT handler list; only the tool
//! events take `[{ matcher, hooks: [...] }]`.

use std::fs;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::jsonfile::{self, Failure, Policy};
use super::out::Out;
use crate::agents::antigravity::approval::{APPROVAL_TIMEOUT_S, expand_skill_template};
use crate::base::json::remove_key;
use crate::base::paths::{home_text, process_env};

const BLOCK: &str = "nomo";
/// Seconds. Our own work is hard-capped at 4 s; the slack covers run.sh's first-ever runtime probe.
const TIMEOUT: u32 = 10;
const FLAT_EVENTS: [&str; 4] = ["SessionStart", "PreInvocation", "PostInvocation", "Stop"];
const TOOL_EVENTS: [&str; 1] = ["PostToolUse"];
/// The tools the phone approves: shell commands and file writes/edits.
pub const APPROVAL_MATCHER: &str = "^(run_command|write_file|write_to_file|edit_file|replace_file_content|multi_replace_file_content)$";
const PLUGIN_MARK: &str = ".installed-by-nomo";

/// A command that answers `fallback` itself when the script is gone (the folder moved or was deleted without
/// --uninstall): a missing script would exit 127, and `PreToolUse` is FAIL-CLOSED. `exec` keeps the script the
/// hook's direct child.
fn guarded(script: &str, args: &str, fallback: &str) -> String {
    format!("[ -x '{script}' ] && exec '{script}'{args} || printf '%s\\n' '{fallback}'")
}

/// The "nomo" block for plugin folder `root`.
pub fn block(root: &str) -> Value {
    let hook = format!("{root}/scripts/antigravity-hook.sh");
    let approve = format!("{root}/scripts/antigravity-approve.sh");
    let handler = |event: &str| json!({ "type": "command", "command": guarded(&hook, &format!(" {event}"), "{}"), "timeout": TIMEOUT });
    let mut b = Map::new();
    b.insert("enabled".to_owned(), json!(true));
    for e in FLAT_EVENTS {
        b.insert(e.to_owned(), json!([handler(e)]));
    }
    for e in TOOL_EVENTS {
        b.insert(
            e.to_owned(),
            json!([{ "matcher": "*", "hooks": [handler(e)] }]),
        );
    }
    b.insert(
        "PreToolUse".to_owned(),
        json!([{
            "matcher": APPROVAL_MATCHER,
            "hooks": [{ "type": "command", "command": guarded(&approve, "", r#"{"decision":"allow"}"#), "timeout": APPROVAL_TIMEOUT_S }],
        }]),
    );
    Value::Object(b)
}

fn policy() -> Policy {
    Policy {
        missing: || Value::Object(Map::new()),
        dangling: "nothing was changed",
        // Antigravity's installer never refused a hard-linked file or an unwritable folder (behaviour kept).
        hard_links: None,
        check_writable: false,
        blank_is_empty: true,
        jsonc: false,
        new_file_mode: None,
        create_parent: false,
        attempts: 1,
        validate: |_, _| Ok(()),
        pause_env: None,
        gate_env: None,
    }
}

struct Leg {
    out: Out,
    root: String,
    home: String,
    verbose: bool,
}

impl Leg {
    fn fail(&self, msg: &str) -> i32 {
        self.out.err(&format!("antigravity-install: {msg}"));
        1
    }
    /// The technical lines, for --verbose. The default output is for people.
    fn detail(&self, line: &str) {
        if self.verbose {
            self.out.say(&format!("antigravity-install: {line}"));
        }
    }
    fn config_dir(&self) -> String {
        format!("{}/.gemini/config", self.home)
    }
    fn plugin_dest(&self) -> String {
        format!("{}/plugins/nomo", self.config_dir())
    }
    fn plugin_src(&self) -> String {
        format!("{}/antigravity-plugin", self.root)
    }

    fn claim_plugin(&self) -> Result<(), String> {
        let src = self.plugin_src();
        if !Path::new(&format!("{src}/plugin.json")).exists() {
            return Err(format!(
                "{src} is missing — this does not look like a nomo plugin directory"
            ));
        }
        let dest = self.plugin_dest();
        if Path::new(&dest).exists() && !Path::new(&format!("{dest}/{PLUGIN_MARK}")).exists() {
            return Err(format!(
                "{dest} already exists and was not installed by Nomo — move it aside and run this again"
            ));
        }
        Ok(())
    }

    /// Build the folder beside its final place, then swap it in, so a crash never leaves half a plugin.
    fn write_plugin(&self) -> Result<(), Failure> {
        let dest = self.plugin_dest();
        let pid = std::process::id();
        let tmp = format!("{dest}.{pid}.tmp");
        let _ = fs::remove_dir_all(&tmp);
        let result = self.build_and_swap(&dest, &tmp, pid);
        let _ = fs::remove_dir_all(&tmp);
        result
    }

    fn build_and_swap(&self, dest: &str, tmp: &str, pid: u32) -> Result<(), Failure> {
        if let Some(parent) = Path::new(dest).parent() {
            fs::create_dir_all(parent)?;
        }
        copy_tree(Path::new(&self.plugin_src()), Path::new(tmp))?;
        if let Ok(skills) = fs::read_dir(format!("{tmp}/skills")) {
            for entry in skills.filter_map(Result::ok) {
                let f = entry.path().join("SKILL.md");
                let Ok(text) = fs::read_to_string(&f) else {
                    continue;
                };
                fs::write(
                    &f,
                    expand_skill_template(&text, &self.root).map_err(Failure::Unexpected)?,
                )?;
            }
        }
        fs::write(
            format!("{tmp}/{PLUGIN_MARK}"),
            "Installed by Nomo (nomo setup antigravity-install). Remove with --uninstall.\n",
        )?;
        // Swap: the old folder steps aside, the new one moves in, then the old one is deleted. At no moment is
        // there no plugin, and a failed move-in puts the old one back.
        let old = format!("{dest}.{pid}.old");
        let had_old = Path::new(dest).exists();
        if had_old {
            fs::rename(dest, &old)?;
        }
        if let Err(e) = fs::rename(tmp, dest) {
            if had_old {
                let _ = fs::rename(&old, dest);
            }
            return Err(e.into());
        }
        let _ = fs::remove_dir_all(&old);
        Ok(())
    }

    fn remove_plugin(&self) -> std::io::Result<bool> {
        let dest = self.plugin_dest();
        if !Path::new(&format!("{dest}/{PLUGIN_MARK}")).exists() {
            return Ok(false);
        }
        fs::remove_dir_all(&dest)?;
        Ok(true)
    }

    /// An imported copy of Nomo's CLAUDE CODE plugin ("nomo-cc") would run its Claude hooks inside
    /// Antigravity and report every session twice. Found, never touched: the user removes it.
    fn claude_plugin_imports(&self) -> Vec<String> {
        let mut found = Vec::new();
        for dir in [
            format!("{}/.gemini/config/plugins", self.home),
            format!("{}/.gemini/antigravity-cli/plugins", self.home),
            format!("{}/.gemini/antigravity/plugins", self.home),
        ] {
            for name in super::dir_names(&dir) {
                let manifest_named = |f: &str| {
                    fs::read_to_string(format!("{dir}/{name}/{f}"))
                        .ok()
                        .and_then(|t| crate::base::json::parse_object(&t))
                        .is_some_and(|m| m.get("name").and_then(Value::as_str) == Some("nomo-cc"))
                };
                if name == "nomo-cc"
                    || manifest_named("plugin.json")
                    || manifest_named(".claude-plugin/plugin.json")
                {
                    found.push(format!("{dir}/{name}"));
                }
            }
        }
        found
    }

    fn paired(&self) -> bool {
        let dir = process_env("NOMO_CC_DIR")
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| format!("{}/.config/cc-status", self.home));
        fs::read_to_string(format!("{dir}/config.json"))
            .ok()
            .and_then(|t| crate::base::json::parse_object(&t))
            .is_some_and(|c| c.get("e2eKeyB64").is_some_and(Value::is_string))
    }
}

/// `cpSync(src, dest, { recursive: true })`: files and folders; a symbolic link is copied as a link.
fn copy_tree(src: &Path, dest: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let to = dest.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else if kind.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(entry.path())?, &to)?;
            #[cfg(windows)]
            fs::copy(entry.path(), &to).map(|_| ())?;
        } else {
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// `nomo setup antigravity-install <args>` for the plugin folder `root`.
pub fn main(out: Out, root: &str, args: &[String]) -> i32 {
    let leg = Leg {
        out,
        root: root.to_owned(),
        home: home_text(&process_env),
        verbose: args.iter().any(|a| a == "--verbose"),
    };
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                out.say("usage: nomo setup antigravity-install [--uninstall] [--verbose]");
                return 0;
            }
            "--uninstall" | "--verbose" => {}
            other => return leg.fail(&format!("unknown argument: {other}")),
        }
    }
    let uninstall = args.iter().any(|a| a == "--uninstall");
    match leg.run(uninstall) {
        Ok(code) => code,
        Err(Failure::Refused(msg)) => leg.fail(&msg),
        Err(Failure::Unexpected(msg)) => leg.fail(&format!("could not finish — {msg}")),
    }
}

impl Leg {
    fn run(&self, uninstall: bool) -> Result<i32, Failure> {
        let hooks = format!("{}/hooks.json", self.config_dir());
        let policy = policy();
        if uninstall {
            let changed = Path::new(&hooks).exists()
                && jsonfile::update(&hooks, &policy, |doc| {
                    if let Some(obj) = doc.as_object_mut() {
                        remove_key(obj, BLOCK);
                    }
                    Ok(())
                })?
                .wrote;
            let plugin = self.remove_plugin()?;
            self.detail(&format!(
                "hooks -> {}",
                if changed {
                    format!("removed the \"{BLOCK}\" block from {hooks}")
                } else {
                    "no Nomo block found".to_owned()
                }
            ));
            self.detail(&format!(
                "plugin -> {}",
                if plugin {
                    format!("removed {}", self.plugin_dest())
                } else {
                    "none found".to_owned()
                }
            ));
            self.out.say(if changed || plugin {
                "✅ Nomo is removed from Antigravity. Restart Antigravity to finish. Your phone stays connected for your other coding apps."
            } else {
                "Nomo wasn't set up in Antigravity, so there was nothing to remove."
            });
        } else {
            let root = &self.root;
            // The root is written inside single quotes in every hook command (and double quotes in the skills).
            if root.contains(['\'', '"', '$', '\\', '`', '\r', '\n']) {
                return Ok(self.fail(&format!(
                    "the plugin path contains one of ' \" $ \\ ` or a line break and cannot be written into a command: {root}"
                )));
            }
            for f in ["antigravity-status.mjs", "antigravity-approve.mjs"] {
                let path = format!("{root}/dist/{f}");
                if !Path::new(&path).exists() {
                    return Ok(self.fail(&format!(
                        "{path} is missing — run 'bun build.ts' from the repo root first"
                    )));
                }
            }
            let hook = format!("{root}/scripts/antigravity-hook.sh");
            if !Path::new(&hook).exists()
                || !Path::new(&format!("{root}/scripts/antigravity-approve.sh")).exists()
            {
                return Ok(self.fail(&format!(
                    "{hook} is missing — this does not look like a nomo plugin directory"
                )));
            }
            if !Path::new(&self.config_dir()).exists() {
                return Ok(self.fail("Antigravity doesn't seem to be set up on this computer yet — open it once, then run this again."));
            }
            self.claim_plugin().map_err(Failure::Refused)?; // every refusal before the first write
            let changed = jsonfile::update(&hooks, &policy, |doc| {
                if let Some(obj) = doc.as_object_mut() {
                    obj.insert(BLOCK.to_owned(), block(root));
                }
                Ok(())
            })?
            .wrote;
            self.write_plugin()?;
            self.detail(&format!(
                "hooks -> {hooks}{}",
                if changed { "" } else { " (already up to date)" }
            ));
            self.detail(&format!(
                "         block \"{BLOCK}\": {}, PreToolUse (phone approvals: shell commands + file writes)",
                FLAT_EVENTS
                    .iter()
                    .chain(TOOL_EVENTS.iter())
                    .copied()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            self.detail(&format!(
                "plugin -> {} (/nomo-pair /nomo-status /nomo-approvals /nomo-reset /nomo-unpair)",
                self.plugin_dest()
            ));
            self.out.say(if self.paired() {
                "✅ Antigravity is connected to Nomo. Restart Antigravity, then type /nomo-status to check."
            } else {
                "✅ Antigravity is connected to Nomo. Restart Antigravity, then type /nomo-pair."
            });
        }
        if let Some(dir) = self.claude_plugin_imports().first() {
            self.detail(&format!("found an imported Claude Code plugin: {dir}"));
            self.out.say("⚠️ Antigravity also has the Claude Code version of Nomo (\"nomo-cc\") imported. It would show every session twice — please remove it by running: agy plugin uninstall nomo-cc");
        }
        Ok(0)
    }
}
