//! Nomo's own hook lines for Cursor, Devin and Muse Code: how `nomo setup` writes them (`setup/cursor.rs`,
//! `setup/devin.rs`, `setup/muse.rs`), which lines are Nomo's in either shape, and how many sit on one event of the agent's
//! config. THE ONE PLACE for these rules (NOM-340; they were `lineFor`/`OWNED_RE`/`isOurs` in
//! cursor-install.mjs and `devinHooks`/`OWNED`/`OWNED_DIRECT`/`isOurs` in devin-install.mjs), so what `status`
//! calls a duplicate is exactly what a re-install removes (NOM-247: re-running 2.5.4's installer after 2.5.5
//! adds its own line beside 2.5.5's, because 2.5.4 only knows its own shape).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::IgnoredAny;

/// The installers that merge Nomo's lines into a file the agent shares with other tools. Antigravity's
/// installer owns one NAMED block (`"nomo"`), so its file cannot hold Nomo twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installer {
    Cursor,
    Devin,
    Muse,
}

impl Installer {
    /// The bundle and entry names start with it: `cursor-status`, `devin-status`, `devin-approve`.
    const fn entry_prefix(self) -> &'static str {
        match self {
            Installer::Cursor => "cursor-",
            Installer::Devin => "devin-",
            Installer::Muse => "muse-",
        }
    }

    /// The entries whose line keeps a shell between the agent and the hold ([`held_command`]).
    const fn held_entries(self) -> &'static [&'static str] {
        match self {
            Installer::Cursor => &[],
            Installer::Devin => &["approve"],
            Installer::Muse => &["approve", "ask"],
        }
    }
}

/// The platform pick every hook line starts with (plan 4.1, NOM-245): shell built-ins only, no fork. macOS
/// takes the universal nomo-darwin; Linux reads `uname -m`'s answer from /proc/sys/kernel/arch (6.1+); on an
/// older kernel the name stays `nomo-linux-`, which never exists, and the line takes its run.sh clause.
/// Claude Code's launcher (`engine/nomo-hook.sh`, NOM-333) carries the same pick without the trailing `; `;
/// `test/hook-shim.test.ts` keeps the two in step. Never edit this text: lines already written must still match.
pub const PICK: &str = "if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; ";
const DIRECT_PICK: &str = PICK;

// ── writing them ─────────────────────────────────────────────────────────────────────────────────
//
// `root` is the plugin folder WITHOUT a trailing slash (`~/.nomo/plugin`). It is written inside single quotes,
// so the installers refuse a root holding a quote (and `$`, `\`, a backtick, which the skills' double quotes
// would expand).

/// `'<root>/bin/'"$NOMOB"`: the engine file for this machine, picked by [`PICK`].
fn engine_file(root: &str) -> String {
    format!("'{root}/bin/'\"$NOMOB\"")
}

/// The engine binary directly (NOM-245) once run.sh has seen it answer --version: its stamp in the state
/// folder is newer than the binary (NOM-250: a corrupt or foreign binary must never meet `exec`).
fn engine_guard(root: &str) -> String {
    let bin = engine_file(root);
    format!(
        "[ -x {bin} ] && [ \"$HOME/.config/cc-status/engine-ok\"'{root}/bin/'\"$NOMOB\" -nt {bin} ] && "
    )
}

/// A Cursor line (`lineFor`): the engine directly, else the 2.5.4 command byte for byte, whose run.sh asks
/// first. `entry` is `cursor-status` or the opt-in `cursor-approve` (NOM-289).
pub fn cursor_command(root: &str, entry: &str) -> String {
    let bin = engine_file(root);
    let guard = engine_guard(root);
    format!("{PICK}{guard}exec {bin} {entry}; '{root}/scripts/run.sh' '{root}/dist/{entry}.mjs'")
}

/// Devin's status line (`devinHooks` S).
pub fn devin_status_command(root: &str) -> String {
    cursor_command(root, "devin-status")
}

/// Devin's approval line (`devinHooks` A). No `exec`, and `; exit 0` at the end ON PURPOSE: Devin SIGKILLs the
/// hook's direct child when it gives up, so a shell must stay between Devin and the hold for the hold to
/// notice (its parent pid changes) and withdraw the phone card.
pub fn devin_approve_command(root: &str) -> String {
    held_command(root, "devin-approve")
}

fn held_command(root: &str, entry: &str) -> String {
    let bin = engine_file(root);
    let guard = engine_guard(root);
    format!(
        "{PICK}{guard}{{ {bin} {entry}; exit 0; }}; '{root}/scripts/run.sh' '{root}/dist/{entry}.mjs'; exit 0"
    )
}

/// Muse Code's line for `muse-<entry>` (`status`, `ask` or `approve`), on macOS and Linux.
pub fn muse_command(root: &str, entry: &str) -> String {
    let name = format!("muse-{entry}");
    if Installer::Muse.held_entries().contains(&entry) {
        held_command(root, &name)
    } else {
        cursor_command(root, &name)
    }
}

/// The published engine on Windows, as `~/.nomo` holds it.
const WINDOWS_ENGINE: &str = r"\bin\nomo-windows-x86_64.exe";

/// Muse Code's line on Windows, where it runs hooks through `cmd.exe`: the quoted engine and its entry. With or
/// without `cmd`'s own quote stripping that starts the same file, as long as the path holds none of
/// [`CMD_SPECIAL`] (the installer refuses such a path). `cmd.exe` is the process between Muse and a hold.
pub fn muse_windows_command(root: &str, entry: &str) -> String {
    format!(
        "\"{}{WINDOWS_ENGINE}\" muse-{entry}",
        root.replace('/', "\\")
    )
}

/// Characters `cmd.exe` gives a meaning to.
pub const CMD_SPECIAL: [char; 14] = [
    '"', '%', '!', '^', '&', '|', '<', '>', '(', ')', '@', '\r', '\n', ';',
];

/// [`muse_windows_command`]'s shape, for any plugin folder.
fn is_muse_windows_command(value: &str) -> bool {
    value
        .strip_prefix('"')
        .and_then(|rest| rest.split_once("\" muse-"))
        .is_some_and(|(engine, entry)| {
            !engine.contains('"')
                && engine.len() > WINDOWS_ENGINE.len()
                && engine.ends_with(WINDOWS_ENGINE)
                && ["status", "ask", "approve"].contains(&entry)
        })
}

/// One of Nomo's commands as the installer writes it, in either shape: the checkout root (with its trailing
/// slash) when it matches.
pub fn command_root(installer: Installer, value: &str) -> Option<&str> {
    command_line(installer, value).map(|(root, _)| root)
}

/// Which of Nomo's lines a command is: a status line (either shape) or an approval line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    Status,
    /// Devin's `devin-approve`, Muse's `muse-approve` and `muse-ask`, or Cursor's opt-in `cursor-approve` (NOM-289), which the installer writes
    /// with `failClosed: true`.
    Approve,
}

/// [`command_root`] plus which line it is.
fn command_line(installer: Installer, value: &str) -> Option<(&str, Line)> {
    old_command_parts(installer, value)
        .map(|(root, tail)| {
            let line = if tail.starts_with("status") {
                Line::Status
            } else {
                Line::Approve
            };
            (root, line)
        })
        .or_else(|| direct_command_root(installer, value))
}

/// 2.5.5's shape: `<pick>[ -x '<root>bin/'"$NOMOB" ] && `, the stamp test
/// `[ "$HOME/.config/cc-status/engine-ok"'<root>bin/'"$NOMOB" -nt '<root>bin/'"$NOMOB" ] && ` (NOM-250; optional:
/// 2.5.5 builds before it wrote none, and both are ours), then `exec '<root>bin/'"$NOMOB" <agent>-status; `
/// or (Devin only) `{ '<root>bin/'"$NOMOB" devin-approve; exit 0; }; `, then the old command for the SAME
/// root and entry (status without, approve with its `; exit 0`). Cursor's phone gate (NOM-289) is the status
/// shape with `cursor-approve`, in this shape only and always with the stamp test (no 2.5.4 line ever named
/// it, and it shipped after NOM-250).
fn direct_command_root(installer: Installer, value: &str) -> Option<(&str, Line)> {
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
    let (rest, stamped) = rest
        .strip_prefix(stamp.as_str())
        .map_or((rest, false), |r| (r, true));
    let prefix = installer.entry_prefix();
    let held = || {
        installer.held_entries().iter().find_map(|entry| {
            let r =
                rest.strip_prefix(format!("{{ {bin} {prefix}{entry}; exit 0; }}; ").as_str())?;
            Some((r, format!("{entry}.mjs'; exit 0"), Line::Approve))
        })
    };
    let (rest, wanted_tail, line) =
        if let Some(r) = rest.strip_prefix(format!("exec {bin} {prefix}status; ").as_str()) {
            (r, "status.mjs'".to_owned(), Line::Status)
        } else if installer != Installer::Cursor {
            held()?
        } else {
            // The gate arrived (2.5.6) after the stamp test (2.5.5): an unstamped one was never written by us.
            if !stamped {
                return None;
            }
            let r = rest.strip_prefix(format!("exec {bin} cursor-approve; ").as_str())?;
            let old = format!("'{root}scripts/run.sh' '{root}dist/cursor-approve.mjs'");
            return (r == old).then_some((root, Line::Approve));
        };
    let (old, tail) = old_command_parts(installer, rest)?;
    (old == root && tail == wanted_tail).then_some((root, line))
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
        Installer::Muse => &["status.mjs'", "approve.mjs'; exit 0", "ask.mjs'; exit 0"],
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

/// A Cursor entry. Ours only with no key but the ones the installer writes (`isOurs`): `command` and
/// `timeout`, plus `failClosed` on the approval line only. A `matcher`, or `failClosed` on a status line,
/// means somebody made it their own, and a re-install leaves it alone.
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
    /// Its value is free too, but only the approval line carries it.
    #[serde(default, rename = "failClosed")]
    fail_closed: Option<IgnoredAny>,
}

/// A Devin or Muse Code entry: ours when every command in its non-empty `hooks` list is ours (`isOurs`).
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
    cursor_entry_line(entry).is_some()
}

fn cursor_entry_line(entry: &CursorEntry) -> Option<Line> {
    let CursorEntry::Line(entry) = entry else {
        return None;
    };
    let (_, line) = command_line(Installer::Cursor, &entry.command)?;
    (line == Line::Approve || entry.fail_closed.is_none()).then_some(line)
}

fn group_is_ours(installer: Installer, entry: &DevinEntry) -> bool {
    let DevinEntry::Group { hooks } = entry else {
        return false;
    };
    !hooks.is_empty()
        && hooks.iter().all(|h| {
            matches!(h, DevinHook::Line { command } if command_root(installer, command).is_some()
                || (installer == Installer::Muse && is_muse_windows_command(command)))
        })
}

fn any_event_twice<E>(text: &str, is_ours: impl Fn(&E) -> bool) -> bool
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

/// Which of Nomo's lines this Cursor `hooks.json` entry is, if it is Nomo's at all (`isOurs`,
/// `isOurApprove` without their event test): an object whose `command` is one of ours and with no key but
/// `command` and `timeout` (plus `failClosed` on the approval line). `serde_json::Value` because the installer
/// edits the user's own file, whose every other key must survive untouched.
pub fn cursor_entry(entry: &serde_json::Value) -> Option<Line> {
    CursorEntry::deserialize(entry)
        .ok()
        .and_then(|e| cursor_entry_line(&e))
}

/// Is this Devin `config.json` hooks entry Nomo's (`isOurs`): every command in its non-empty `hooks` list
/// is one of ours?
pub fn devin_entry(entry: &serde_json::Value) -> bool {
    DevinEntry::deserialize(entry).is_ok_and(|e| group_is_ours(Installer::Devin, &e))
}

/// [`devin_entry`] for a hooks entry in Muse Code's `settings.json`, which has the same shape.
pub fn muse_entry(entry: &serde_json::Value) -> bool {
    DevinEntry::deserialize(entry).is_ok_and(|e| group_is_ours(Installer::Muse, &e))
}

/// Is Cursor's opt-in phone gate on (NOM-289): does this `hooks.json` text hold Nomo's approval line on
/// `beforeShellExecution`? Text that is not one JSON object reads as no.
pub fn cursor_approvals_on(config_text: &str) -> bool {
    let mut scratch = None;
    let Some(file) =
        crate::base::json::from_object_text::<HooksFile<CursorEntry>>(config_text, &mut scratch)
    else {
        return false;
    };
    matches!(
        file.hooks.get("beforeShellExecution"),
        Some(EventList::List(entries))
            if entries.iter().any(|e| cursor_entry_line(e) == Some(Line::Approve))
    )
}

/// Does this config text (Cursor's `hooks.json`, Devin's `config.json`) hold more than one of Nomo's
/// entries on one event? Then every hook on that event runs twice, and a Devin approval shows two phone
/// cards. Text that is not one JSON object reads as no.
/// ponytail: a Devin config with comments (JSONC) reads as no; the installer writes strict JSON, so only a
/// hand-commented file after an install hides a duplicate. Add a JSONC reader if that turns up.
pub fn duplicated(installer: Installer, config_text: &str) -> bool {
    match installer {
        Installer::Cursor => any_event_twice(config_text, cursor_entry_is_ours),
        Installer::Devin | Installer::Muse => {
            any_event_twice(config_text, |e| group_is_ours(installer, e))
        }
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

    fn cursor_approve(root: &str) -> String {
        cursor_new(root).replace("cursor-status", "cursor-approve")
    }

    /// NOM-289: the opt-in phone gate's line is ours (with `failClosed`, which only it may carry), counts as a
    /// duplicate like any other, and is what "approvals on" reads.
    #[test]
    fn the_cursor_approval_line_is_ours_and_switches_the_gate() {
        let r = "/h/.nomo/plugin/";
        let approve = cursor_approve(r);
        assert_eq!(command_root(Installer::Cursor, &approve), Some(r));
        for bad in [
            cursor_old(r).replace("cursor-status", "cursor-approve"),
            approve.replacen("dist/cursor-approve", "dist/cursor-status", 1),
            format!("{approve}; exit 0"),
            // Without the engine-ok stamp test: never a line of ours (the gate shipped after NOM-250).
            approve.replacen(
                &format!("[ \"$HOME/.config/cc-status/engine-ok\"'{r}bin/'\"$NOMOB\" -nt '{r}bin/'\"$NOMOB\" ] && "),
                "",
                1,
            ),
        ] {
            assert_eq!(command_root(Installer::Cursor, &bad), None, "{bad}");
        }
        let on = json!({"version": 1, "hooks": {
            "beforeShellExecution": [{"command": "herdr guard"}, {"command": approve, "timeout": 86400, "failClosed": true}],
            "stop": [{"command": cursor_new(r), "timeout": 10}],
        }})
        .to_string();
        assert!(cursor_approvals_on(&on));
        assert!(!duplicated(Installer::Cursor, &on));
        let twice = json!({"hooks": {"beforeShellExecution": [
            {"command": approve, "failClosed": true}, {"command": approve, "timeout": 5},
        ]}})
        .to_string();
        assert!(duplicated(Installer::Cursor, &twice));
        // `failClosed` makes a STATUS line the user's own; a `matcher` makes the approval line theirs.
        let users = json!({"hooks": {
            "stop": [{"command": cursor_new(r)}, {"command": cursor_new(r), "failClosed": true}],
            "beforeShellExecution": [{"command": approve, "matcher": "rm"}],
        }})
        .to_string();
        assert!(!duplicated(Installer::Cursor, &users));
        assert!(!cursor_approvals_on(&users));
        // Only on its own event, and only Nomo's line.
        for off in [
            json!({"hooks": {"stop": [{"command": approve, "failClosed": true}]}}).to_string(),
            json!({"hooks": {"beforeShellExecution": [{"command": cursor_new(r)}]}}).to_string(),
            "not json".to_owned(),
        ] {
            assert!(!cursor_approvals_on(&off), "{off}");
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

    /// The builders write exactly the spelled-out lines above, and what the installers write is what the
    /// recognisers (so a re-install, `status-cmd` and the Devin plugin's stand-down) take as Nomo's: the
    /// installer and its engine twins are one code since NOM-340 (devin-install.test.ts › the engine's twins).
    #[test]
    fn the_lines_the_installers_write_are_ours() {
        let (r, slash) = ("/h/.nomo/plugin", "/h/.nomo/plugin/");
        assert_eq!(cursor_command(r, "cursor-status"), cursor_new(slash));
        assert_eq!(cursor_command(r, "cursor-approve"), cursor_approve(slash));
        assert_eq!(devin_status_command(r), devin_status(slash));
        assert_eq!(devin_approve_command(r), devin_approve(slash));
        let status = json!({"command": cursor_command(r, "cursor-status"), "timeout": 10});
        assert_eq!(cursor_entry(&status), Some(Line::Status));
        let approve = json!({"command": cursor_command(r, "cursor-approve"), "timeout": 86400, "failClosed": true});
        assert_eq!(cursor_entry(&approve), Some(Line::Approve));
        for command in [devin_status_command(r), devin_approve_command(r)] {
            let entry = json!({"hooks": [{"type": "command", "command": command, "timeout": 10}]});
            assert!(devin_entry(&entry), "{command}");
        }
    }
}
