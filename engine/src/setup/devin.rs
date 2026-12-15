//! `nomo setup devin-install`: wire Nomo into Devin (the Devin CLI and Devin Desktop's "Devin Local" agent).
//! The port of plugin/scripts/devin-install.mjs (NOM-340), same flags, lines and refusals.
//!
//!   nomo setup devin-install              install / refresh
//!   nomo setup devin-install --uninstall  remove exactly what install wrote
//!   add --verbose for the technical lines
//!
//! Devin reads user-level hooks from the `"hooks"` key of ~/.config/devin/config.json, the file that also
//! holds the user's other Devin settings, which are NOT ours (see jsonfile.rs for the file rules):
//! - an entry is ours only if every command in its `hooks` list is one of our lines (`installer_lines.rs`,
//!   any checkout path). Ours is replaced in place, otherwise appended;
//! - uninstall removes only ours, and drops an event / the `hooks` key only when removing ours emptied it;
//! - Devin's config is JSON "with comment support": a file that only parses once comments are stripped is
//!   copied to config.json.nomo-backup first, then written back without its comments (said in one line).
//!
//! The `PermissionRequest` hook (and `PreToolUse` for `ask_user_question`) is the phone hold. Devin hooks are
//! FAIL-OPEN. Its command keeps a shell between Devin and the hold (see `devin_approve_command`).
//!
//! The /nomo-* skills go to ~/.config/devin/skills/<name>/SKILL.md, GENERATED from the native plugin's own
//! skills (plugin/devin-skills, which Devin shows as /nomo:*) with this folder's path in place of the
//! plugin-cache search, so the two never drift. Each carries [`SKILL_MARK`]; a same-named skill without it is
//! the user's and is skipped with a note, never overwritten.

use std::fs;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::jsonfile::{self, Failure, Policy};
use super::out::Out;
use crate::agents::devin::approval::APPROVAL_TIMEOUT_S;
use crate::agents::installer_lines::{devin_approve_command, devin_entry, devin_status_command};
use crate::base::json::remove_key;
use crate::base::paths::{home_text, process_env};

/// Seconds for the status hook: one awaited 2 s POST plus, on a session's first prompt, a few `ps`.
const STATUS_TIMEOUT: u32 = 10;
/// Says a user-level skill is ours. Never change it without a migration.
pub const SKILL_MARK: &str = "nomo-devin-install";
/// The plugin skills' search for the plugin cache: a single quoted checkout path takes its place.
const PLUGIN_CACHE_GLOB: &str = "\"$HOME\"/.local/share/devin/cli/plugins/cache/*nomo*/*/plugin";

/// Nomo's entries for plugin folder `root`, event by event (`devinHooks`).
pub fn devin_hooks(root: &str) -> Vec<(&'static str, Value)> {
    let status = || json!({ "type": "command", "command": devin_status_command(root), "timeout": STATUS_TIMEOUT });
    let approve = || json!({ "type": "command", "command": devin_approve_command(root), "timeout": APPROVAL_TIMEOUT_S });
    vec![
        ("UserPromptSubmit", json!({ "hooks": [status()] })),
        // Devin's question: held for the phone's answer (it fires PreToolUse, never PermissionRequest).
        (
            "PreToolUse",
            json!({ "matcher": "^ask_user_question$", "hooks": [approve()] }),
        ),
        ("PostToolUse", json!({ "hooks": [status()] })),
        ("Stop", json!({ "hooks": [status()] })),
        ("SessionEnd", json!({ "hooks": [status()] })),
        ("PermissionRequest", json!({ "hooks": [approve()] })),
    ]
}

fn policy() -> Policy {
    Policy {
        missing: || Value::Object(Map::new()),
        dangling: "nothing was changed",
        hard_links: Some("nothing was changed"),
        check_writable: true,
        blank_is_empty: false,
        jsonc: true,
        new_file_mode: Some(0o600),
        create_parent: true,
        attempts: 5,
        validate: |path, doc| match doc.get("hooks") {
            None | Some(Value::Object(_)) => Ok(()),
            Some(_) => Err(format!(
                "{path}: \"hooks\" is not an object — nothing was changed"
            )),
        },
        gate_env: Some("NOMO_DEVIN_INSTALL_TEST_GATE"),
    }
}

/// `config` with Nomo's entries for `root` merged into `config.hooks` (`mergeHooks`): ours replaced in place,
/// otherwise appended; stale ours on events we no longer register go; nothing else changes.
///
/// # Errors
///
/// An event we write whose value is not a list (nothing is changed).
pub fn merge_hooks(config: &mut Value, root: &str) -> Result<(), String> {
    let want = devin_hooks(root);
    let Some(obj) = config.as_object_mut() else {
        return Ok(());
    };
    if !obj.contains_key("hooks") {
        obj.insert("hooks".to_owned(), Value::Object(Map::new()));
    }
    let Some(hooks) = obj.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    // An event we write whose value is not a list is the user's data in a shape we don't know: refuse
    // rather than replace it with [].
    for (event, _) in &want {
        if hooks.get(*event).is_some_and(|v| !v.is_array()) {
            return Err(format!(
                "\"hooks.{event}\" in Devin's config.json is not a list — fix or move it, nothing was changed"
            ));
        }
    }
    // `retain` keeps the order of the events that stay (preserve_order).
    hooks.retain(|event, list| {
        if want.iter().any(|(w, _)| w == event) {
            return true;
        }
        let Some(items) = list.as_array_mut() else {
            return true;
        };
        let had = items.len();
        items.retain(|e| !devin_entry(e));
        items.len() == had || !items.is_empty()
    });
    for (event, entry) in want {
        let list = hooks
            .entry(event.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        let Some(items) = list.as_array_mut() else {
            continue;
        };
        match items.iter().position(devin_entry) {
            None => items.push(entry),
            Some(at) => {
                let mut i = 0;
                items.retain(|e| {
                    let keep = i == at || !devin_entry(e);
                    i += 1;
                    keep
                });
                if let Some(slot) = items.get_mut(at) {
                    *slot = entry;
                }
            }
        }
    }
    Ok(())
}

/// `config` without any of Nomo's entries (`removeHooks`).
pub fn remove_hooks(config: &mut Value) {
    let Some(obj) = config.as_object_mut() else {
        return;
    };
    let Some(hooks) = obj.get_mut("hooks").and_then(Value::as_object_mut) else {
        return;
    };
    let mut removed = false;
    hooks.retain(|_, list| {
        let Some(items) = list.as_array_mut() else {
            return true;
        };
        let had = items.len();
        items.retain(|e| !devin_entry(e));
        if items.len() == had {
            return true;
        }
        removed = true;
        !items.is_empty()
    });
    if removed && hooks.is_empty() {
        remove_key(obj, "hooks");
    }
}

/// The user-level twin of plugin skill `text` for plugin folder `root` (`userSkill`): named nomo-<name>,
/// /nomo:x read as /nomo-x, and the plugin-cache loop pointed at `root` alone.
///
/// # Errors
///
/// A skill that runs a bundle but no longer has the plugin-cache search (the template drifted).
pub fn user_skill(text: &str, root: &str) -> Result<String, String> {
    if !text.contains(PLUGIN_CACHE_GLOB) && text.contains("dist/") {
        return Err("a Devin skill no longer has the plugin-cache search".to_owned());
    }
    // `/^name: (\S+)$/m`, first match only.
    let mut renamed = false;
    let mut body = String::with_capacity(text.len() + 16);
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            body.push('\n');
        }
        // A CRLF file keeps its `\r`: matched without it, written back with it.
        let (bare, cr) = line.strip_suffix('\r').map_or((line, ""), |l| (l, "\r"));
        match bare.strip_prefix("name: ") {
            Some(name) if !renamed && !name.is_empty() && !name.contains(char::is_whitespace) => {
                renamed = true;
                body.push_str("name: nomo-");
                body.push_str(name);
                body.push_str(cr);
            }
            _ => body.push_str(line),
        }
    }
    let body = body
        .replace("/nomo:", "/nomo-")
        .replace(PLUGIN_CACHE_GLOB, &format!("\"{root}\""))
        .replace(
            "reinstall: devin plugins install KarrixLee/nomo",
            "re-run: bunx nomo-ai --devin",
        );
    Ok(format!("{}\n\n<!-- {SKILL_MARK} -->\n", body.trim_end()))
}

struct Leg {
    out: Out,
    root: String,
    home: String,
}

struct Skills {
    written: Vec<String>,
    skipped: Vec<String>,
    changed: bool,
}

impl Leg {
    fn say(&self, line: &str) {
        self.out.say(&format!("devin-install: {line}"));
    }
    fn fail(&self, msg: &str) -> i32 {
        self.out.err(&format!("devin-install: {msg}"));
        1
    }
    fn skills_dir(&self) -> String {
        format!("{}/.config/devin/skills", self.home)
    }
    fn skill_file(&self, name: &str) -> String {
        format!("{}/{name}/SKILL.md", self.skills_dir())
    }

    fn install_skills(&self) -> Result<Skills, Failure> {
        let src_dir = format!("{}/devin-skills", self.root);
        fs::read_dir(&src_dir)?;
        let names = super::dir_names(&src_dir);
        let mut skills = Skills {
            written: Vec::new(),
            skipped: Vec::new(),
            changed: false,
        };
        for name in names {
            let src = format!("{src_dir}/{name}/SKILL.md");
            if !Path::new(&src).exists() {
                continue;
            }
            let dest = self.skill_file(&format!("nomo-{name}"));
            if Path::new(&dest).exists() && !ours_skill(&dest) {
                skills.skipped.push(format!("/nomo-{name}"));
                continue;
            }
            let text =
                user_skill(&fs::read_to_string(&src)?, &self.root).map_err(Failure::Unexpected)?;
            if fs::read_to_string(&dest).ok().as_deref() != Some(text.as_str()) {
                if let Some(dir) = Path::new(&dest).parent() {
                    fs::create_dir_all(dir)?;
                }
                fs::write(&dest, &text)?;
                skills.changed = true;
            }
            skills.written.push(format!("/nomo-{name}"));
        }
        Ok(skills)
    }

    fn uninstall_skills(&self) -> Result<Vec<String>, Failure> {
        let mut removed = Vec::new();
        for name in super::dir_names(&self.skills_dir()) {
            let file = self.skill_file(&name);
            if !name.starts_with("nomo-") || !ours_skill(&file) {
                continue;
            }
            fs::remove_file(&file)?;
            // The user put something else in it: it stays.
            let _ = fs::remove_dir(format!("{}/{name}", self.skills_dir()));
            removed.push(format!("/{name}"));
        }
        Ok(removed)
    }
}

fn ours_skill(path: &str) -> bool {
    super::read_text(path).is_some_and(|t| t.contains(SKILL_MARK))
}

/// `nomo setup devin-install <args>` for the plugin folder `root`.
pub fn main(out: Out, root: &str, args: &[String]) -> i32 {
    let leg = Leg {
        out,
        root: root.to_owned(),
        home: home_text(&process_env),
    };
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                out.say("usage: nomo setup devin-install [--uninstall] [--verbose]");
                return 0;
            }
            "--uninstall" | "--verbose" => {}
            other => return leg.fail(&format!("unknown argument: {other}")),
        }
    }
    let uninstall = args.iter().any(|a| a == "--uninstall");
    let verbose = args.iter().any(|a| a == "--verbose");
    match leg.run(uninstall, verbose) {
        Ok(code) => code,
        Err(Failure::Refused(msg)) => leg.fail(&msg),
        Err(Failure::Unexpected(msg)) => leg.fail(&format!("could not finish — {msg}")),
    }
}

impl Leg {
    fn run(&self, uninstall: bool, verbose: bool) -> Result<i32, Failure> {
        let config = format!("{}/.config/devin/config.json", self.home);
        let policy = policy();
        let comments = |backup: Option<&String>| {
            if let Some(at) = backup {
                self.say(&format!(
                    "your config.json had comments; they were removed (original kept at {at})"
                ));
            }
        };
        if uninstall {
            let r = if Path::new(&config).exists() {
                jsonfile::update(&config, &policy, |doc| {
                    remove_hooks(doc);
                    Ok(())
                })?
            } else {
                jsonfile::Outcome::default()
            };
            let removed = self.uninstall_skills()?;
            self.say(if r.wrote {
                "removed Nomo's hooks from Devin — restart devin"
            } else {
                "no Nomo hooks found in Devin's config"
            });
            if !removed.is_empty() {
                self.say(&format!("removed the {} skills", removed.join(" ")));
            }
            comments(r.backup.as_ref());
            if verbose {
                self.say(&format!("config -> {config}"));
            }
            return Ok(0);
        }
        // One install wins. The plugin defers to this installer's entries, so writing them now would silently
        // switch a working plugin install over to this folder: say so and leave it.
        let lock = super::read_text(&format!(
            "{}/.local/share/devin/cli/plugins/lock.json",
            self.home
        ))
        .unwrap_or_default();
        if crate::agents::devin::hook::plugin_installed(&lock) {
            self.say("Nomo is already installed as a Devin plugin — nothing to do");
            return Ok(0);
        }
        let root = &self.root;
        // The root is written inside single quotes in the hook commands.
        if root.contains(['\'', '"', '$', '\\', '`', '\r', '\n']) {
            return Ok(self.fail(&format!(
                "the plugin path contains a quote, $, \\, ` or a line break and cannot be written safely into a hook command: {root} — nothing was changed"
            )));
        }
        for f in ["dist/devin-status.mjs", "dist/devin-approve.mjs"] {
            if !Path::new(&format!("{root}/{f}")).exists() {
                return Ok(self.fail(&format!(
                    "{root}/{f} is missing — run 'bun build.ts' from the repo root first"
                )));
            }
        }
        if !Path::new(&format!("{root}/scripts/run.sh")).exists() {
            return Ok(self.fail(&format!(
                "{root}/scripts/run.sh is missing — this does not look like a nomo plugin directory"
            )));
        }
        let r = jsonfile::update(&config, &policy, |doc| merge_hooks(doc, root))?;
        let skills = self.install_skills()?;
        self.say(if r.wrote || skills.changed {
            "Devin sessions will now show in Nomo — restart devin (and Devin Desktop)"
        } else {
            "already set up — nothing changed"
        });
        for s in &skills.skipped {
            let name = s.strip_prefix('/').unwrap_or(s);
            self.say(&format!(
                "skipped {s}: you already have your own skill with that name ({}) — left as is",
                self.skill_file(name)
            ));
        }
        comments(r.backup.as_ref());
        if verbose {
            self.say(&format!("config -> {config}"));
            self.say(&format!(
                "status hook   -> {root}/dist/devin-status.mjs (UserPromptSubmit, PostToolUse, Stop, SessionEnd)"
            ));
            self.say(&format!(
                "approval hook -> {root}/dist/devin-approve.mjs (PermissionRequest, PreToolUse ask_user_question, timeout {APPROVAL_TIMEOUT_S}s)"
            ));
            self.say(&format!(
                "skills -> {} in {}/",
                skills.written.join(" "),
                self.skills_dir()
            ));
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The native Devin PLUGIN's command for `bundle` (`devinPluginHooks`): the plugin root is the REPO root,
    /// known only at run time from Devin's env; `--via=devin-plugin` makes it stand down while the installer's
    /// entries are present. Test-only: it pins the repo-root hooks.json.
    fn plugin_command(bundle: &str, exec: bool) -> String {
        let root = r#"R="${DEVIN_PLUGIN_ROOT:-${PLUGIN_ROOT:-}}"; "#;
        let at = r#"[ -n "$R" ] && [ -f "$R/plugin/scripts/run.sh" ] && "#;
        let ok = r#"[ -n "$R" ] && [ -x "$R/plugin/bin/$NOMOB" ] && [ "$HOME/.config/cc-status/engine-ok$R/plugin/bin/$NOMOB" -nt "$R/plugin/bin/$NOMOB" ] && "#;
        let entry = bundle.strip_suffix(".mjs").unwrap_or(bundle);
        let direct = if exec {
            format!(r#"{ok}exec "$R/plugin/bin/$NOMOB" {entry} --via=devin-plugin; "#)
        } else {
            format!(r#"{ok}{{ "$R/plugin/bin/$NOMOB" {entry} --via=devin-plugin; exit 0; }}; "#)
        };
        let pick = crate::agents::installer_lines::PICK;
        let run = if exec { "exec " } else { "" };
        format!(
            r#"{root}{pick}{direct}{at}{run}/bin/sh "$R/plugin/scripts/run.sh" "$R/plugin/dist/{bundle}" --via=devin-plugin; exit 0"#
        )
    }

    /// Root hooks.json is exactly the installer's hooks with the plugin's commands: same events, matchers and
    /// timeouts (the pin moved here from devin-install.test.ts with the installer).
    #[test]
    fn root_hooks_json_is_the_installer_hooks_for_the_plugin() {
        let plugin: Value =
            serde_json::from_str(include_str!("../../../hooks.json")).unwrap_or_default();
        let mut want = Map::new();
        for (event, mut entry) in devin_hooks("") {
            if let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_array_mut) {
                for h in hooks {
                    let approve = h["command"]
                        .as_str()
                        .is_some_and(|c| c.contains("devin-approve.mjs"));
                    h["command"] = json!(if approve {
                        plugin_command("devin-approve.mjs", false)
                    } else {
                        plugin_command("devin-status.mjs", true)
                    });
                }
            }
            want.insert(event.to_owned(), Value::Array(vec![entry]));
        }
        assert_eq!(plugin, Value::Object(want));
    }

    #[test]
    fn a_crlf_skill_is_renamed_and_keeps_its_line_ends() {
        let text = "---\r\nname: pair\r\ndescription: x\r\n---\r\nbody\r\n";
        let Ok(out) = user_skill(text, "/r/plugin") else {
            panic!("a plain skill is accepted");
        };
        assert!(out.contains("name: nomo-pair\r\n"), "{out:?}");
    }

    #[test]
    fn a_user_skill_points_at_the_folder_and_is_marked() {
        let text = format!(
            "---\nname: pair\n---\nRun /nomo:status.\nfor NOMOR in {PLUGIN_CACHE_GLOB}; do x dist/pair.mjs; done\nreinstall: devin plugins install KarrixLee/nomo\nname: other\n"
        );
        let skill = user_skill(&text, "/h/.nomo/plugin").unwrap_or_default();
        assert!(skill.starts_with("---\nname: nomo-pair\n"));
        assert!(skill.contains("\nname: other\n"));
        assert!(skill.contains("Run /nomo-status."));
        assert!(skill.contains("for NOMOR in \"/h/.nomo/plugin\"; do"));
        assert!(skill.contains("re-run: bunx nomo-ai --devin"));
        assert!(skill.ends_with("\n\n<!-- nomo-devin-install -->\n"));
        assert!(user_skill("run dist/x.mjs", "/r").is_err());
    }

    #[test]
    fn merge_replaces_ours_in_place_and_keeps_the_rest() {
        let mut config = json!({
            "theme": "dark",
            "hooks": {
                "Stop": [
                    { "hooks": [{ "type": "command", "command": "mine" }] },
                    { "hooks": [{ "type": "command", "command": "'/old/scripts/run.sh' '/old/dist/devin-status.mjs'" }] },
                    { "hooks": [{ "type": "command", "command": "'/old2/scripts/run.sh' '/old2/dist/devin-status.mjs'" }] },
                ],
                "Gone": [{ "hooks": [{ "type": "command", "command": "'/old/scripts/run.sh' '/old/dist/devin-status.mjs'" }] }],
            },
        });
        assert!(merge_hooks(&mut config, "/n/plugin").is_ok());
        let stop = config["hooks"]["Stop"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(stop.len(), 2);
        assert_eq!(
            stop.first().map(|e| e["hooks"][0]["command"].clone()),
            Some(json!("mine"))
        );
        assert_eq!(
            stop.get(1).map(|e| e["hooks"][0]["command"].clone()),
            Some(json!(devin_status_command("/n/plugin")))
        );
        assert!(config["hooks"].get("Gone").is_none());
        assert_eq!(config["theme"], "dark");
        remove_hooks(&mut config);
        assert_eq!(config["hooks"]["Stop"].as_array().map(Vec::len), Some(1));
        let mut bad = json!({ "hooks": { "Stop": {} } });
        assert!(merge_hooks(&mut bad, "/n").is_err());
    }

    /// `devinHooks(root)` as the `{ event: [entry] }` object a fresh install writes under `hooks`.
    fn want(root: &str) -> Value {
        Value::Object(
            devin_hooks(root)
                .into_iter()
                .map(|(event, entry)| (event.to_owned(), json!([entry])))
                .collect(),
        )
    }
    fn group(command: &str, timeout: u32) -> Value {
        json!({ "hooks": [{ "type": "command", "command": command, "timeout": timeout }] })
    }
    fn line(hooks: &Value, event: &str) -> String {
        hooks[event][0]["hooks"][0]["command"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// An older install's question entry ran the STATUS command: a re-run swaps it for the approval command,
    /// in place (ported from devin-install.test.ts with the installer, NOM-340).
    #[test]
    fn an_older_question_entry_becomes_the_approval_command_in_place() {
        let mut old = json!({ "hooks": { "PreToolUse": [{ "matcher": "^ask_user_question$", "hooks": [
            { "type": "command", "command": "'/r/scripts/run.sh' '/r/dist/devin-status.mjs'", "timeout": 10 },
        ] }] } });
        assert!(merge_hooks(&mut old, "/r").is_ok());
        assert_eq!(old["hooks"]["PreToolUse"], want("/r")["PreToolUse"]);
    }

    /// 2.5.4's run.sh lines (NOM-245) and a 2.5.5 build's lines from before NOM-250 (no stamp test) are ours
    /// and replaced in place; a stamp test naming another root than the binary's is not ours.
    #[test]
    fn older_shapes_of_our_lines_are_replaced_in_place() {
        let now = want("/r");
        let stamp =
            r#"[ "$HOME/.config/cc-status/engine-ok"'/r/bin/'"$NOMOB" -nt '/r/bin/'"$NOMOB" ] && "#;
        let unstamped = |event: &str| line(&now, event).replacen(stamp, "", 1);
        assert!(!unstamped("Stop").contains("engine-ok"));
        let shapes = [
            (
                "'/r/scripts/run.sh' '/r/dist/devin-status.mjs'".to_owned(),
                "'/r/scripts/run.sh' '/r/dist/devin-approve.mjs'; exit 0".to_owned(),
            ),
            (unstamped("Stop"), unstamped("PermissionRequest")),
        ];
        for (stop, approve) in shapes {
            assert!(devin_entry(&group(&stop, 10)) && devin_entry(&group(&approve, 86400)));
            let mut old = json!({ "hooks": { "Stop": [group(&stop, 10)], "PermissionRequest": [group(&approve, 86400)] } });
            assert!(merge_hooks(&mut old, "/r").is_ok());
            assert_eq!(old["hooks"]["Stop"], now["Stop"], "{stop}");
            assert_eq!(
                old["hooks"]["PermissionRequest"], now["PermissionRequest"],
                "{approve}"
            );
        }
        for (event, entry) in devin_hooks("/r") {
            assert!(devin_entry(&entry), "{event}");
        }
        let elsewhere = line(&now, "Stop").replacen("engine-ok\"'/r/", "engine-ok\"'/x/", 1);
        assert!(!devin_entry(&group(&elsewhere, 10)));
    }

    /// NOM-247: 2.5.4's entry beside today's, today's twice, 2.5.4's twice: one Nomo entry per event stays,
    /// the user's own where it was; the first 2.5.4 entry becomes today's.
    #[test]
    fn a_doubled_install_keeps_one_entry_per_event() {
        let today = want("/r");
        let old = group("'/r/scripts/run.sh' '/r/dist/devin-status.mjs'", 10);
        let mine = json!({ "hooks": [{ "type": "command", "command": "./mine.sh" }] });
        let (stop, approve, post) = (
            &today["Stop"][0],
            &today["PermissionRequest"][0],
            &today["PostToolUse"][0],
        );
        let mut doubled = json!({ "hooks": {
            "Stop": [stop, mine, old],
            "PermissionRequest": [approve, approve],
            "PostToolUse": [old, mine, old],
        } });
        assert!(merge_hooks(&mut doubled, "/r").is_ok());
        assert_eq!(doubled["hooks"]["Stop"], json!([stop, mine]));
        assert_eq!(
            doubled["hooks"]["PermissionRequest"],
            today["PermissionRequest"]
        );
        assert_eq!(doubled["hooks"]["PostToolUse"], json!([post, mine]));
    }

    /// Uninstall removes only ours, and drops an event (or the `hooks` key) only when removing ours emptied it.
    #[test]
    fn uninstall_drops_an_event_or_hooks_only_when_ours_emptied_it() {
        let mut fresh = json!({ "version": 1 });
        assert!(merge_hooks(&mut fresh, "/r").is_ok());
        remove_hooks(&mut fresh);
        assert_eq!(fresh, json!({ "version": 1 }));
        // An event the user left EMPTY themselves is not ours to delete.
        let mut theirs_empty = json!({ "hooks": { "Stop": [], "Notification": [] } });
        assert!(merge_hooks(&mut theirs_empty, "/r").is_ok());
        remove_hooks(&mut theirs_empty);
        assert_eq!(theirs_empty, json!({ "hooks": { "Notification": [] } }));
        // An entry mixing our command with someone else's is not ours.
        let mixed = json!({ "hooks": { "Stop": [{ "hooks": [
            { "type": "command", "command": "'/r/scripts/run.sh' '/r/dist/devin-status.mjs'" },
            { "type": "command", "command": "./x.sh" },
        ] }] } });
        let mut after = mixed.clone();
        remove_hooks(&mut after);
        assert_eq!(after, mixed);
    }

    /// An event we write that is not a list is the user's data: refused, nothing changed; an event we never
    /// write keeps its odd value.
    #[test]
    fn an_event_of_ours_that_is_not_a_list_is_refused() {
        let mut bad = json!({ "hooks": { "PermissionRequest": { "mine": true } } });
        let before = bad.clone();
        assert!(
            merge_hooks(&mut bad, "/r").is_err_and(|e| e.contains("\"hooks.PermissionRequest\""))
        );
        assert_eq!(bad, before);
        let mut custom = json!({ "hooks": { "Custom": { "mine": true } } });
        assert!(merge_hooks(&mut custom, "/r").is_ok());
        assert_eq!(custom["hooks"]["Custom"], json!({ "mine": true }));
    }

    /// Every plugin skill carries exactly the plugin-cache search `user_skill` swaps for the checkout, and its
    /// own name (devin-install.test.ts › native Devin plugin › manifest).
    #[test]
    fn every_plugin_skill_has_the_search_user_skill_swaps() {
        let skills = [
            (
                "approvals",
                include_str!("../../../plugin/devin-skills/approvals/SKILL.md"),
            ),
            (
                "pair",
                include_str!("../../../plugin/devin-skills/pair/SKILL.md"),
            ),
            (
                "reset",
                include_str!("../../../plugin/devin-skills/reset/SKILL.md"),
            ),
            (
                "status",
                include_str!("../../../plugin/devin-skills/status/SKILL.md"),
            ),
            (
                "unpair",
                include_str!("../../../plugin/devin-skills/unpair/SKILL.md"),
            ),
            (
                "usage",
                include_str!("../../../plugin/devin-skills/usage/SKILL.md"),
            ),
        ];
        for (name, text) in skills {
            assert!(text.contains(PLUGIN_CACHE_GLOB), "{name}");
            assert!(text.contains(&format!("name: {name}")), "{name}");
            assert!(!text.contains("__NOMO_ROOT__"), "{name}");
            let skill = user_skill(text, "/h/p").unwrap_or_default();
            assert!(skill.contains("for NOMOR in \"/h/p\"; do"), "{name}");
            assert!(!skill.contains("plugins/cache"), "{name}");
        }
    }
}
