//! Nomo's own hook lines as `nomo-ai --cursor` and `nomo-ai --devin` write them, in both shapes, and how
//! many sit on one event of the agent's config. The rules are the installers' (`OWNED_RE` and `isOurs` in
//! plugin/scripts/cursor-install.mjs, `OWNED` / `OWNED_DIRECT` and `isOurs` in devin-install.mjs), so what
//! `status` calls a duplicate is exactly what a re-install removes (NOM-247: re-running 2.5.4's installer
//! after 2.5.5 adds its own line beside 2.5.5's, because 2.5.4 only knows its own shape).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::IgnoredAny;

/// The two installers that merge Nomo's lines into a file the agent shares with other tools. Antigravity's
/// installer owns one NAMED block (`"nomo"`), so its file cannot hold Nomo twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installer {
    Cursor,
    Devin,
}

impl Installer {
    /// The bundle and entry names start with it: `cursor-status`, `devin-status`, `devin-approve`.
    const fn entry_prefix(self) -> &'static str {
        match self {
            Installer::Cursor => "cursor-",
            Installer::Devin => "devin-",
        }
    }
}

/// The platform pick every hook line starts with (plan 4.1): `PICK` in the installers.
const DIRECT_PICK: &str = "if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; ";

/// One of Nomo's commands as the installer writes it, in either shape: the checkout root (with its trailing
/// slash) when it matches.
pub fn command_root(installer: Installer, value: &str) -> Option<&str> {
    old_command_parts(installer, value)
        .map(|(root, _)| root)
        .or_else(|| direct_command_root(installer, value))
}

/// 2.5.5's shape: `<pick>[ -x '<root>bin/'"$NOMOB" ] && `, the stamp test
/// `[ "$HOME/.config/cc-status/engine-ok"'<root>bin/'"$NOMOB" -nt '<root>bin/'"$NOMOB" ] && ` (NOM-250; optional:
/// 2.5.5 builds before it wrote none, and both are ours), then `exec '<root>bin/'"$NOMOB" <agent>-status; `
/// or (Devin only) `{ '<root>bin/'"$NOMOB" devin-approve; exit 0; }; `, then the old command for the SAME
/// root and entry (status without, approve with its `; exit 0`).
fn direct_command_root(installer: Installer, value: &str) -> Option<&str> {
    let test = value.strip_prefix(DIRECT_PICK)?.strip_prefix("[ -x ")?;
    // The root holds no quote (the installer refuses such a path), so it ends at the first `bin/'`.
    let quoted = test.strip_prefix('\'')?;
    let root = quoted.get(..quoted.find("bin/'")?)?;
    if root.is_empty() || !root.ends_with('/') {
        return None;
    }
    let bin = format!("'{root}bin/'\"$NOMOB\"");
    let rest = test.strip_prefix(bin.as_str())?.strip_prefix(" ] && ")?;
    let stamp =
        format!("[ \"$HOME/.config/cc-status/engine-ok\"'{root}bin/'\"$NOMOB\" -nt {bin} ] && ");
    let rest = rest.strip_prefix(stamp.as_str()).unwrap_or(rest);
    let prefix = installer.entry_prefix();
    let (rest, wanted_tail) =
        if let Some(r) = rest.strip_prefix(format!("exec {bin} {prefix}status; ").as_str()) {
            (r, "status.mjs'")
        } else if installer == Installer::Devin {
            let r = rest.strip_prefix(format!("{{ {bin} devin-approve; exit 0; }}; ").as_str())?;
            (r, "approve.mjs'; exit 0")
        } else {
            return None;
        };
    let (old, tail) = old_command_parts(installer, rest)?;
    (old == root && tail == wanted_tail).then_some(root)
}

/// 2.5.4's shape, by hand (`regex` has no back-references): `'<root>scripts/run.sh' '<root>dist/<entry>.mjs'`.
/// Cursor: `^'([^']+\/)scripts\/run\.sh' '\1dist\/cursor-status\.mjs'$`; Devin:
/// `^'([^']+\/)scripts\/run\.sh' '\1dist\/devin-(status|approve)\.mjs'(; exit 0)?$`. Returns the root and
/// what follows `dist/<agent>-`.
fn old_command_parts(installer: Installer, value: &str) -> Option<(&str, &str)> {
    let rest = value.strip_prefix('\'')?;
    let close = rest.find('\'')?;
    let root = rest.get(..close)?.strip_suffix("scripts/run.sh")?;
    if root.is_empty() || !root.ends_with('/') {
        return None;
    }
    let tail = rest
        .get(close..)?
        .strip_prefix("' '")?
        .strip_prefix(root)?
        .strip_prefix("dist/")?
        .strip_prefix(installer.entry_prefix())?;
    let allowed: &[&str] = match installer {
        Installer::Cursor => &["status.mjs'"],
        Installer::Devin => &[
            "status.mjs'",
            "status.mjs'; exit 0",
            "approve.mjs'",
            "approve.mjs'; exit 0",
        ],
    };
    allowed.contains(&tail).then_some((root, tail))
}

// ── counting them in the agent's config ──────────────────────────────────────────────────────────

/// The one key both files share: `"hooks": { "<event>": [ … ] }`. Everything else is the user's.
#[derive(Deserialize)]
struct HooksFile<E> {
    #[serde(default = "BTreeMap::new")]
    hooks: BTreeMap<String, EventList<E>>,
}

/// An event's value. Not a list: the user's data in a shape the installers refuse, so nothing of ours.
#[derive(Deserialize)]
#[serde(untagged)]
enum EventList<E> {
    List(Vec<E>),
    Other(IgnoredAny),
}

/// A Cursor entry. Ours only with no key but the two the installer writes (`isOurs`): a `matcher` or
/// `failClosed` means somebody made it their own, and a re-install leaves it alone.
#[derive(Deserialize)]
#[serde(untagged)]
enum CursorEntry {
    Line(CursorLine),
    Other(IgnoredAny),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CursorLine {
    command: String,
    /// Its value is free (ours across versions, and a user may tune it).
    #[serde(default, rename = "timeout")]
    _timeout: Option<IgnoredAny>,
}

/// A Devin entry: ours when every command in its non-empty `hooks` list is ours (`isOurs`).
#[derive(Deserialize)]
#[serde(untagged)]
enum DevinEntry {
    Group { hooks: Vec<DevinHook> },
    Other(IgnoredAny),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DevinHook {
    Line { command: String },
    Other(IgnoredAny),
}

fn cursor_entry_is_ours(entry: &CursorEntry) -> bool {
    matches!(entry, CursorEntry::Line(line) if command_root(Installer::Cursor, &line.command).is_some())
}

fn devin_entry_is_ours(entry: &DevinEntry) -> bool {
    let DevinEntry::Group { hooks } = entry else {
        return false;
    };
    !hooks.is_empty()
        && hooks.iter().all(|h| {
            matches!(h, DevinHook::Line { command } if command_root(Installer::Devin, command).is_some())
        })
}

fn any_event_twice<E>(text: &str, is_ours: fn(&E) -> bool) -> bool
where
    E: for<'de> Deserialize<'de>,
{
    let mut scratch = None;
    let Some(file) = crate::base::json::from_object_text::<HooksFile<E>>(text, &mut scratch) else {
        return false;
    };
    file.hooks.values().any(|value| match value {
        EventList::List(entries) => entries.iter().filter(|e| is_ours(e)).count() > 1,
        EventList::Other(_) => false,
    })
}

/// Does this config text (Cursor's `hooks.json`, Devin's `config.json`) hold more than one of Nomo's
/// entries on one event? Then every hook on that event runs twice, and a Devin approval shows two phone
/// cards. Text that is not one JSON object reads as no.
/// ponytail: a Devin config with comments (JSONC) reads as no; the installer writes strict JSON, so only a
/// hand-commented file after an install hides a duplicate. Add a JSONC reader if that turns up.
pub fn duplicated(installer: Installer, config_text: &str) -> bool {
    match installer {
        Installer::Cursor => any_event_twice(config_text, cursor_entry_is_ours),
        Installer::Devin => any_event_twice(config_text, devin_entry_is_ours),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `[ -x <bin> ] && ` plus the stamp test today's installers write (NOM-250).
    fn guard(root: &str) -> String {
        let bin = format!("'{root}bin/'\"$NOMOB\"");
        format!(
            "[ -x {bin} ] && [ \"$HOME/.config/cc-status/engine-ok\"'{root}bin/'\"$NOMOB\" -nt {bin} ] && "
        )
    }
    /// The same line as 2.5.5 builds wrote it before NOM-250: no stamp test.
    fn unstamped(line: &str, root: &str) -> String {
        line.replacen(
            &guard(root),
            &format!("[ -x '{root}bin/'\"$NOMOB\" ] && "),
            1,
        )
    }
    fn cursor_new(root: &str) -> String {
        let bin = format!("'{root}bin/'\"$NOMOB\"");
        let guard = guard(root);
        format!(
            "{DIRECT_PICK}{guard}exec {bin} cursor-status; '{root}scripts/run.sh' '{root}dist/cursor-status.mjs'"
        )
    }
    fn cursor_old(root: &str) -> String {
        format!("'{root}scripts/run.sh' '{root}dist/cursor-status.mjs'")
    }
    fn devin_status(root: &str) -> String {
        let bin = format!("'{root}bin/'\"$NOMOB\"");
        let guard = guard(root);
        format!(
            "{DIRECT_PICK}{guard}exec {bin} devin-status; '{root}scripts/run.sh' '{root}dist/devin-status.mjs'"
        )
    }
    fn devin_approve(root: &str) -> String {
        let bin = format!("'{root}bin/'\"$NOMOB\"");
        let guard = guard(root);
        format!(
            "{DIRECT_PICK}{guard}{{ {bin} devin-approve; exit 0; }}; '{root}scripts/run.sh' '{root}dist/devin-approve.mjs'; exit 0"
        )
    }

    #[test]
    fn devin_commands_are_recognised_in_both_shapes() {
        let (status, approve) = (devin_status("/r/p/"), devin_approve("/r/p/"));
        assert_eq!(command_root(Installer::Devin, &status), Some("/r/p/"));
        assert_eq!(command_root(Installer::Devin, &approve), Some("/r/p/"));
        // Without the stamp test (2.5.5 before NOM-250) they are still ours.
        for line in [&status, &approve] {
            let old = unstamped(line, "/r/p/");
            assert!(!old.contains("engine-ok"), "{old}");
            assert_eq!(command_root(Installer::Devin, &old), Some("/r/p/"), "{old}");
        }
        assert_eq!(
            command_root(
                Installer::Devin,
                "'/r/p/scripts/run.sh' '/r/p/dist/devin-status.mjs'"
            ),
            Some("/r/p/")
        );
        // Mixed roots, a swapped entry, or a status line with the approval's tail are not ours.
        for bad in [
            status.replace("'/r/p/scripts", "'/other/scripts"),
            status.replace("exec '/r/p/bin", "exec '/x/bin"),
            approve.replace("devin-approve.mjs", "devin-status.mjs"),
            format!("{status}; exit 0"),
            status.replacen("if [ -d", "if  [ -d", 1),
            // A stamp test naming another root than the binary's.
            status.replacen("engine-ok\"'/r/p/", "engine-ok\"'/x/", 1),
            cursor_new("/r/p/"),
        ] {
            assert_eq!(command_root(Installer::Devin, &bad), None, "{bad}");
        }
    }

    #[test]
    fn cursor_commands_are_recognised_in_both_shapes() {
        let new = cursor_new("/r/p/");
        assert_eq!(command_root(Installer::Cursor, &new), Some("/r/p/"));
        assert_eq!(
            command_root(Installer::Cursor, &unstamped(&new, "/r/p/")),
            Some("/r/p/")
        );
        assert_eq!(
            command_root(Installer::Cursor, &cursor_old("/r/p/")),
            Some("/r/p/")
        );
        for bad in [
            new.replace("'/r/p/scripts", "'/other/scripts"),
            new.replacen("engine-ok\"'/r/p/", "engine-ok\"'/x/", 1),
            format!("{new}; exit 0"),
            format!("{}; exit 0", cursor_old("/r/p/")),
            devin_status("/r/p/"),
            cursor_old("/r/p/").replace("cursor-status", "cursor-approve"),
        ] {
            assert_eq!(command_root(Installer::Cursor, &bad), None, "{bad}");
        }
    }

    #[test]
    fn a_cursor_event_with_two_nomo_lines_is_a_duplicate() {
        let r = "/h/.nomo/plugin/";
        // The raw downgrade: 2.5.5's line, then 2.5.4's appended beside it.
        let raw = json!({"version": 1, "hooks": {
            "stop": [{"command": cursor_new(r), "timeout": 10}, {"command": cursor_old(r), "timeout": 10}],
        }});
        assert!(duplicated(Installer::Cursor, &raw.to_string()));
        let same_twice =
            json!({"hooks": {"stop": [{"command": cursor_new(r)}, {"command": cursor_new(r)}]}});
        assert!(duplicated(Installer::Cursor, &same_twice.to_string()));
        // Today's stamped line beside a pre-NOM-250 one: both are ours.
        let stamped_and_not = json!({"hooks": {"stop": [{"command": cursor_new(r)}, {"command": unstamped(&cursor_new(r), r)}]}});
        assert!(duplicated(Installer::Cursor, &stamped_and_not.to_string()));
        // One per event, across events, is a healthy install.
        let healthy = json!({"version": 1, "hooks": {
            "stop": [{"command": cursor_new(r), "timeout": 10}, {"command": "herdr hook"}],
            "sessionStart": [{"command": cursor_new(r), "timeout": 10}],
        }});
        assert!(!duplicated(Installer::Cursor, &healthy.to_string()));
        // An entry somebody made their own (an extra key) is not ours, so not a duplicate.
        let owned_by_user = json!({"hooks": {"stop": [{"command": cursor_new(r)}, {"command": cursor_old(r), "matcher": "x"}]}});
        assert!(!duplicated(Installer::Cursor, &owned_by_user.to_string()));
        for junk in [
            "",
            "[]",
            "{\"hooks\": 3}",
            "not json",
            "{\"hooks\": {\"stop\": 3}}",
        ] {
            assert!(!duplicated(Installer::Cursor, junk), "{junk}");
        }
    }

    #[test]
    fn a_devin_event_with_two_nomo_entries_is_a_duplicate() {
        let r = "/h/.nomo/plugin/";
        let old_approve = format!("'{r}scripts/run.sh' '{r}dist/devin-approve.mjs'; exit 0");
        let raw = json!({"theme": "dark", "hooks": {
            "PermissionRequest": [{"hooks": [{"type": "command", "command": devin_approve(r), "timeout": 86400}]},
                                  {"hooks": [{"type": "command", "command": old_approve, "timeout": 86400}]}],
            "Stop": [{"hooks": [{"type": "command", "command": devin_status(r)}]}],
        }});
        assert!(duplicated(Installer::Devin, &raw.to_string()));
        let stamped_and_not = json!({"hooks": {"Stop": [
            {"hooks": [{"command": devin_status(r)}]},
            {"hooks": [{"command": unstamped(&devin_status(r), r)}]},
        ]}});
        assert!(duplicated(Installer::Devin, &stamped_and_not.to_string()));
        let healthy = json!({"hooks": {
            "PermissionRequest": [{"hooks": [{"command": devin_approve(r)}]}, {"hooks": [{"command": "./mine.sh"}]}],
            "PreToolUse": [{"matcher": "^ask_user_question$", "hooks": [{"command": devin_approve(r)}]}],
            "Stop": [{"hooks": [{"command": devin_status(r)}]}],
        }});
        assert!(!duplicated(Installer::Devin, &healthy.to_string()));
        // A group mixing ours with somebody else's command is theirs.
        let mixed = json!({"hooks": {"Stop": [
            {"hooks": [{"command": devin_status(r)}]},
            {"hooks": [{"command": devin_status(r)}, {"command": "./mine.sh"}]},
        ]}});
        assert!(!duplicated(Installer::Devin, &mixed.to_string()));
        let empty_group =
            json!({"hooks": {"Stop": [{"hooks": [{"command": devin_status(r)}]}, {"hooks": []}]}});
        assert!(!duplicated(Installer::Devin, &empty_group.to_string()));
    }
}
