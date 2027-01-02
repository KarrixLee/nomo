//! `nomo setup muse-install`: wire Nomo into Muse Code (Meta's `muse`).
//!
//!   nomo setup muse-install              install / refresh
//!   nomo setup muse-install --uninstall  remove exactly what install wrote
//!   add --verbose for the technical lines
//!
//! Muse reads user-level hooks from the `"hooks"` key of `~/.config/muse/settings.json` (or
//! `$XDG_CONFIG_HOME/muse`), the file that also holds the user's other Muse settings: theme, Contributor mode,
//! `managed_hooks_path`. None of those is ours, and none is ever read into a decision or written
//! (`jsonfile.rs` has the file rules):
//! - an entry is ours only if every command in its `hooks` list is one of our lines (`installer_lines.rs`, any
//!   plugin folder). Ours is replaced in place, otherwise appended; other tools' entries keep their place;
//! - uninstall removes only ours, and drops an event / the `hooks` key only when removing ours emptied it;
//! - `schema_version` is written only into a file this installer creates.
//!
//! Three lines (`agents/muse/`): `muse-status` for the state, `muse-ask` in the background (`async`) for what
//! Muse is waiting for and, on Windows only, `muse-approve` for the hold where a session cannot be attached to.
//! Muse's `Interrupt` hook has to be `async` (Muse refuses it otherwise). No skills: Muse has none of Nomo's commands, and
//! `nomo pair` / `nomo status` in a terminal do the same.

use std::path::Path;

use serde_json::{Map, Value, json};

use super::jsonfile::{self, Failure, Policy};
use super::opencode::js_root;
use super::out::Out;
use crate::agents::installer_lines::{CMD_SPECIAL, muse_command, muse_entry, muse_windows_command};
use crate::agents::muse::approval::APPROVE_TIMEOUT_S;
use crate::agents::muse::ask::ASK_TIMEOUT_S;
use crate::base::json::remove_key;
use crate::base::paths::{muse_config_dir, process_env};
use crate::base::places::is_far;

/// Seconds for the status hook: one awaited 2 s POST, and at a prompt one look at Muse's session list (3 s).
const STATUS_TIMEOUT: u32 = 10;
/// Muse's settings format.
const SCHEMA_VERSION: u32 = 1;

/// Nomo's entries for plugin folder `root`, event by event.
pub fn muse_hooks(root: &str, windows: bool) -> Vec<(&'static str, Value)> {
    let line = |entry: &str| {
        if windows {
            muse_windows_command(root, entry)
        } else {
            muse_command(root, entry)
        }
    };
    let status = || json!({ "hooks": [{ "type": "command", "command": line("status"), "timeout": STATUS_TIMEOUT }] });
    let background = |entry: &str, timeout: u32| json!({ "hooks": [{ "type": "command", "command": line(entry), "timeout": timeout, "async": true }] });
    let mut hooks = vec![
        ("UserPromptSubmit", status()),
        ("PostToolUse", status()),
        ("PostToolUseFailure", status()),
        ("Stop", status()),
        ("StopFailure", status()),
        ("SessionEnd", status()),
        ("Interrupt", background("status", STATUS_TIMEOUT)),
        ("Notification", background("ask", ASK_TIMEOUT_S)),
    ];
    if windows {
        hooks.push((
            "PermissionRequest",
            json!({ "hooks": [{
                "type": "command",
                "command": line("approve"),
                "timeout": APPROVE_TIMEOUT_S,
                "statusMessage": "Waiting for your phone. Esc stops this turn.",
            }] }),
        ));
    }
    hooks
}

fn policy() -> Policy {
    Policy {
        missing: || json!({ "schema_version": SCHEMA_VERSION }),
        dangling: "nothing was changed",
        hard_links: Some("nothing was changed"),
        check_writable: true,
        blank_is_empty: false,
        // Muse reads strict JSON: a file that is not is the user's to fix.
        jsonc: false,
        new_file_mode: Some(0o600),
        create_parent: true,
        attempts: 5,
        validate: |path, doc| match doc.get("hooks") {
            None | Some(Value::Object(_)) => Ok(()),
            Some(_) => Err(format!(
                "{path}: \"hooks\" is not an object — nothing was changed"
            )),
        },
        gate_env: Some("NOMO_MUSE_INSTALL_TEST_GATE"),
    }
}

/// `settings` with Nomo's entries merged into its `hooks`: ours replaced in place, otherwise appended; ours on
/// events we no longer register go; nothing else changes.
///
/// # Errors
///
/// An event we write whose value is not a list (nothing is changed).
pub fn merge_hooks(settings: &mut Value, root: &str, windows: bool) -> Result<(), String> {
    let want = muse_hooks(root, windows);
    let Some(hooks) = settings.as_object_mut().and_then(|o| {
        o.entry("hooks")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
    }) else {
        return Ok(());
    };
    // The user's data in a shape we don't know: refuse rather than replace it.
    if let Some((event, _)) = want
        .iter()
        .find(|(event, _)| hooks.get(*event).is_some_and(|v| !v.is_array()))
    {
        return Err(format!(
            "\"hooks.{event}\" in Muse Code's settings.json is not a list — fix or move it, nothing was changed"
        ));
    }
    hooks.retain(|event, list| want.iter().any(|(w, _)| w == event) || !drop_ours(list));
    for (event, entry) in want {
        let Some(items) = hooks
            .entry(event)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
        else {
            continue;
        };
        let at = items.iter().position(muse_entry).unwrap_or(items.len());
        items.retain(|e| !muse_entry(e));
        items.insert(at, entry);
    }
    Ok(())
}

/// Take Nomo's entries out of one event's list. True when that left it empty.
fn drop_ours(list: &mut Value) -> bool {
    let Some(items) = list.as_array_mut() else {
        return false;
    };
    let had = items.len();
    items.retain(|e| !muse_entry(e));
    items.len() != had && items.is_empty()
}

/// `settings` without any of Nomo's entries.
pub fn remove_hooks(settings: &mut Value) {
    let Some(obj) = settings.as_object_mut() else {
        return;
    };
    let Some(hooks) = obj.get_mut("hooks").and_then(Value::as_object_mut) else {
        return;
    };
    let had = hooks.len();
    hooks.retain(|_, list| !drop_ours(list));
    if hooks.len() != had && hooks.is_empty() {
        remove_key(obj, "hooks");
    }
}

fn say(out: Out, line: &str) {
    out.say(&format!("muse-install: {line}"));
}

fn fail(out: Out, msg: &str) -> i32 {
    out.err(&format!("muse-install: {msg}"));
    1
}

/// `nomo setup muse-install <args>` for the plugin folder `root`.
pub fn main(out: Out, root: &str, args: &[String]) -> i32 {
    for a in args {
        match a.as_str() {
            "-h" | "--help" => {
                out.say("usage: nomo setup muse-install [--uninstall] [--verbose]");
                return 0;
            }
            "--uninstall" | "--verbose" => {}
            other => return fail(out, &format!("unknown argument: {other}")),
        }
    }
    let uninstall = args.iter().any(|a| a == "--uninstall");
    let settings = format!("{}/settings.json", muse_config_dir(&process_env));
    let done = if uninstall {
        take_out(out, &settings)
    } else {
        put_in(out, root, &settings)
    };
    match done {
        Ok(code) => {
            if code == 0 && args.iter().any(|a| a == "--verbose") {
                say(out, &format!("settings -> {settings}"));
            }
            code
        }
        Err(Failure::Refused(msg)) => fail(out, &msg),
        Err(Failure::Unexpected(msg)) => fail(out, &format!("could not finish — {msg}")),
    }
}

fn take_out(out: Out, settings: &str) -> Result<i32, Failure> {
    let wrote = Path::new(settings).exists()
        && jsonfile::update(settings, &policy(), |doc| {
            remove_hooks(doc);
            Ok(())
        })?
        .wrote;
    say(
        out,
        if wrote {
            "removed Nomo's hooks from Muse Code — restart muse"
        } else {
            "no Nomo hooks found in Muse Code's settings"
        },
    );
    Ok(0)
}

fn put_in(out: Out, root: &str, settings: &str) -> Result<i32, Failure> {
    if is_far(root) {
        return Ok(fail(
            out,
            &format!(
                "the plugin folder is on a network share ({root}) — put ~/.nomo on a local drive"
            ),
        ));
    }
    // Windows hands the root over as `\\?\C:\…`, where `/` separates nothing: no file under it would be found.
    let root = &js_root(root, cfg!(windows));
    // The root is written inside quotes in the hook commands.
    let unsafe_root = if cfg!(windows) {
        root.contains(CMD_SPECIAL)
    } else {
        root.contains(['\'', '"', '$', '\\', '`', '\r', '\n'])
    };
    if unsafe_root {
        return Ok(fail(
            out,
            &format!(
                "the plugin path contains a character that cannot be written safely into a hook command: {root} — nothing was changed"
            ),
        ));
    }
    let engine = super::ctx::engine_name().unwrap_or("nomo-unsupported");
    let needed: &[&str] = if cfg!(windows) {
        &[]
    } else {
        &[
            "dist/muse-status.mjs",
            "dist/muse-ask.mjs",
            "scripts/run.sh",
        ]
    };
    let engine_file = format!("bin/{engine}");
    let missing = needed
        .iter()
        .copied()
        .chain(cfg!(windows).then_some(engine_file.as_str()))
        .find(|f| !Path::new(&format!("{root}/{f}")).exists());
    if let Some(f) = missing {
        return Ok(fail(
            out,
            &format!("{root}/{f} is missing — this does not look like a nomo plugin directory"),
        ));
    }
    let wrote = jsonfile::update(settings, &policy(), |doc| {
        merge_hooks(doc, root, cfg!(windows))
    })?
    .wrote;
    say(
        out,
        if wrote {
            "Muse Code sessions will now show in Nomo — restart muse"
        } else {
            "already set up — nothing changed"
        },
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::installer_lines::{Installer, duplicated};

    const ROOT: &str = "/Users/a b/.nomo/plugin";

    fn theirs() -> Value {
        json!({
            "schema_version": 1,
            "contributor_mode_enabled": false,
            "managed_hooks_path": "/etc/muse/hooks.json",
            "hooks": {
                "Stop": [{ "hooks": [{ "type": "command", "command": "./mine.sh" }] }],
                "PreToolUse": [{ "matcher": "bash", "hooks": [{ "type": "command", "command": "orca hook" }] }],
            },
            "tui": { "theme": "dark" },
        })
    }

    /// Installing twice writes the same file, repairs an old copy's lines in place, and uninstalling gives the
    /// user's own file back: every other key, other tools' hooks, and their order.
    #[test]
    fn install_repair_and_uninstall_touch_only_nomos_lines() {
        for windows in [false, true] {
            let before = theirs();
            let mut doc = before.clone();
            merge_hooks(&mut doc, "/old/plugin", windows).unwrap();
            merge_hooks(&mut doc, ROOT, windows).unwrap();
            let once = doc.clone();
            merge_hooks(&mut doc, ROOT, windows).unwrap();
            assert_eq!(doc, once);
            let text = serde_json::to_string(&doc).unwrap();
            assert!(
                !text.contains("/old/") && !text.contains(r"\\old\\"),
                "{text}"
            );
            assert!(!duplicated(Installer::Muse, &text));
            assert_eq!(
                doc.pointer("/hooks/Stop/0"),
                before.pointer("/hooks/Stop/0")
            );
            assert_eq!(
                doc.pointer("/hooks/PreToolUse"),
                before.pointer("/hooks/PreToolUse")
            );
            assert_eq!(
                doc.pointer("/hooks/Interrupt/0/hooks/0/async"),
                Some(&json!(true))
            );
            // The held hook is Windows' only route, and nobody else's: an older install's line goes.
            assert_eq!(
                doc.pointer("/hooks/PermissionRequest/0/hooks/0/timeout"),
                windows.then_some(&json!(300))
            );
            let mut moved = doc.clone();
            merge_hooks(&mut moved, ROOT, true).unwrap();
            merge_hooks(&mut moved, ROOT, windows).unwrap();
            assert_eq!(moved, doc);
            for (event, entry) in muse_hooks(ROOT, windows) {
                assert!(muse_entry(&entry), "{event}");
            }
            remove_hooks(&mut doc);
            assert_eq!(doc, before, "windows: {windows}");
        }
    }

    /// Nomo written twice on one event (a hand edit) is one again after an install; somebody's own entry that
    /// only mentions Nomo is not ours; a shape we do not know is refused, not replaced.
    #[test]
    fn duplicates_lookalikes_and_unknown_shapes() {
        let mut doc = json!({});
        merge_hooks(&mut doc, ROOT, false).unwrap();
        let ours = doc.pointer("/hooks/Stop/0").cloned().unwrap();
        let wrapped =
            json!({ "hooks": [{ "type": "command", "command": "echo muse-status.mjs" }] });
        *doc.pointer_mut("/hooks/Stop").unwrap() = json!([ours, wrapped, ours]);
        assert!(duplicated(Installer::Muse, &doc.to_string()));
        merge_hooks(&mut doc, ROOT, false).unwrap();
        assert_eq!(doc.pointer("/hooks/Stop"), Some(&json!([ours, wrapped])));

        let mut odd = json!({ "hooks": { "Stop": { "mine": 1 } } });
        let before = odd.clone();
        assert!(merge_hooks(&mut odd, ROOT, false).is_err());
        assert_eq!(odd, before);
    }

    /// The exact Windows line: quoted, with backslashes, no shell words.
    #[test]
    fn the_windows_line() {
        assert_eq!(
            muse_windows_command("C:/Users/a b/.nomo/plugin", "approve"),
            r#""C:\Users\a b\.nomo\plugin\bin\nomo-windows-x86_64.exe" muse-approve"#
        );
    }
}
