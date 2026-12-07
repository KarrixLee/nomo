//! Codex's `notify` backstop in `$CODEX_HOME/config.toml`: the idempotent wrap and the self-repair of a
//! stale nomo value (`core/notify-wire.ts`).
//!
//! Pairing points Codex's `notify` at nomo's chain, which fires the notify backstop and keeps any earlier
//! notify program after a literal `--`. Re-pairing and third-party installers (one re-embeds the previous
//! notify as `--previous-notify "<json>"`) once compounded this into a triple-nested chain, so the wrap
//! UNWRAPS every nomo layer down to the innermost original program and wraps that exactly once.
//!
//! THE STABLE-PATH FIX (v1.7.9): up to v1.7.8 the value named paths INSIDE a version-pinned plugin cache
//! the host deletes on update, and `config.toml` is never rewritten afterwards, so the backstop broke for
//! good at the first update. The value now names the version-stable hook shim
//! (`~/.config/cc-status/hook-shim.sh codex-notify [-- <original…>]`). The self-repair is the one piece of
//! nomo that edits a user file unasked, so it is fenced: Codex `SessionStart` only, never a notify nomo did
//! not write, a backup before the first change, an atomic write keeping the file's mode, and silence on
//! anything it does not fully understand.

use std::borrow::Cow;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use crate::agents::codex::rollout::{
    CONFIG_TOML_READ_LIMIT, is_toml_table_header, toml_assignment,
};
use crate::base::fsx;
use crate::base::json::{from_json_text, to_js_json};
use crate::base::jsstr::is_js_whitespace;

/// The shim sub-command that runs the notify backstop (the entry whitelist in `hook-shim.sh`).
pub const NOMO_NOTIFY_ENTRY: &str = "codex-notify";

/// The version-STABLE notify program for a `$HOME`: absolute, because Codex execs the array directly.
pub fn nomo_notify_program(home: &str) -> String {
    format!("{home}/.config/cc-status/hook-shim.sh")
}

/// `/(^|\/)<name>$/` on a program path.
fn program_named(program: &str, name: &str) -> bool {
    program == name
        || program
            .strip_suffix(name)
            .is_some_and(|head| head.ends_with('/'))
}

/// `isNomoNotifyChain`: the legacy versioned `notify-chain.sh`, or the stable shim with `codex-notify`.
pub fn is_nomo_notify_chain(arr: &[String]) -> bool {
    let program = arr.first().map_or("", String::as_str);
    program_named(program, "notify-chain.sh")
        || (program_named(program, "hook-shim.sh")
            && arr.get(1).map(String::as_str) == Some(NOMO_NOTIFY_ENTRY))
}

/// `referencesNomoNotify`: one flat string (a re-embedded `--previous-notify` blob) naming either form.
pub fn references_nomo_notify(text: &str) -> bool {
    text.contains("notify-chain.sh")
        || (text.contains("hook-shim.sh") && text.contains(NOMO_NOTIFY_ENTRY))
}

/// `arrayReferencesNomoNotify`: is this notify nomo's work at all? (Repair is repair, never wiring.)
pub fn array_references_nomo_notify(arr: &[String]) -> bool {
    is_nomo_notify_chain(arr) || arr.iter().any(|s| references_nomo_notify(s))
}

/// `unwrapNotify`: the innermost ORIGINAL (non-nomo) notify command, or `None` when nothing non-nomo
/// remains. A nomo chain is peeled past its `--` (no `--`: it wraps nothing). A `--previous-notify <json>`
/// that references nomo is unwrapped too: dropped when it reduces to the host command itself (the mutual
/// re-wrap cycle), to nothing, or is unparseable; otherwise re-embedded holding only the unwrapped command.
pub fn unwrap_notify(arr: &[String]) -> Option<Vec<String>> {
    if arr.is_empty() {
        return None;
    }
    if is_nomo_notify_chain(arr) {
        let sep = arr.iter().position(|s| s == "--")?;
        return unwrap_notify(arr.get(sep + 1..).unwrap_or(&[]));
    }
    if let Some(i) = arr.iter().position(|s| s == "--previous-notify")
        && let Some(embedded_text) = arr.get(i + 1)
        && references_nomo_notify(embedded_text)
    {
        let host: Vec<String> = arr
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i && *j != i + 1)
            .map(|(_, s)| s.clone())
            .collect();
        let mut scratch = None;
        if let Some(embedded) = from_json_text::<Vec<String>>(embedded_text, &mut scratch)
            && let Some(inner) = unwrap_notify(&embedded)
            && !inner.is_empty()
            && inner != host
            && let Ok(inner_json) = to_js_json(&inner)
        {
            let mut out: Vec<String> = arr.get(..i).unwrap_or(&[]).to_vec();
            out.push("--previous-notify".to_owned());
            out.push(inner_json);
            out.extend(arr.get(i + 2..).unwrap_or(&[]).iter().cloned());
            return Some(out);
        }
        return Some(host);
    }
    Some(arr.to_vec())
}

/// `wireNotifyArray`: nomo's stable chain wrapping the innermost original notify, if any. Idempotent: a
/// legacy versioned wrapping is collapsed and re-pointed in place, never nested.
pub fn wire_notify_array(existing: Option<&[String]>, program: &str) -> Vec<String> {
    let original = existing
        .filter(|e| !e.is_empty())
        .and_then(unwrap_notify)
        .filter(|o| !o.is_empty());
    let mut out = vec![program.to_owned(), NOMO_NOTIFY_ENTRY.to_owned()];
    if let Some(original) = original {
        out.push("--".to_owned());
        out.extend(original);
    }
    out
}

/// The root `notify` assignment of `config.toml` (`parseNotifyFromToml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyLine {
    /// No top-level `notify` line.
    Absent,
    /// A one-line array of strings (parsed as JSON, a compatible subset of TOML basic strings).
    Array(Vec<String>),
    /// An assignment that is not that shape (multi-line, non-strings, a trailing comment): never rewritten.
    Unparseable,
}

/// `parseNotifyFromToml`: only the root section (before the first `[table]`) is scanned.
pub fn parse_notify_from_toml(toml: &str) -> NotifyLine {
    for line in toml.split('\n') {
        if is_toml_table_header(line) {
            break;
        }
        let Some(rest) = toml_assignment(line, "notify") else {
            continue;
        };
        let mut scratch = None;
        return from_json_text::<Vec<String>>(rest, &mut scratch)
            .map_or(NotifyLine::Unparseable, NotifyLine::Array);
    }
    NotifyLine::Absent
}

/// `/^\s*notify\s*=/`.
fn starts_notify_assignment(line: &str) -> bool {
    line.trim_start_matches(is_js_whitespace)
        .strip_prefix("notify")
        .is_some_and(|r| r.trim_start_matches(is_js_whitespace).starts_with('='))
}

/// `replaceNotifyInToml`: the root `notify` line replaced in place, or a new one inserted before the first
/// table (with a blank line), or appended. Every other line is carried through byte for byte.
pub fn replace_notify_in_toml(toml: &str, arr: &[String]) -> String {
    let line = format!(
        "notify = {}",
        to_js_json(arr).unwrap_or_else(|_| "[]".to_owned())
    );
    let mut lines: Vec<&str> = toml.split('\n').collect();
    let mut first_table = None;
    for (i, l) in lines.iter_mut().enumerate() {
        if is_toml_table_header(l) {
            first_table = Some(i);
            break;
        }
        if starts_notify_assignment(l) {
            *l = &line;
            return lines.join("\n");
        }
    }
    match first_table {
        None => {
            let sep = if toml.is_empty() || toml.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            format!("{toml}{sep}{line}\n")
        }
        Some(i) => {
            lines.splice(i..i, [line.as_str(), ""]);
            lines.join("\n")
        }
    }
}

/// `tomlMayNeedNotifyRepair`, THE CHEAP GATE: three substring scans, so the common case (already stable,
/// or never wired) costs no parse and no write. Backslashes are stripped first: a host that re-embeds our
/// value writes it doubly escaped, and without the strip an already-stable nomo inside such an embed
/// would be hoisted out on every `SessionStart`, an endless rewrite war over the user's file.
pub fn toml_may_need_notify_repair(toml: &str, program: &str) -> bool {
    let flat: std::borrow::Cow<'_, str> = if toml.contains('\\') {
        toml.replace('\\', "").into()
    } else {
        toml.into()
    };
    if flat.contains("notify-chain.sh") {
        return true;
    }
    if !flat.contains("hook-shim.sh") {
        return false;
    }
    !flat.contains(program)
}

/// Where a rewrite of `config.toml` lands (NOM-265). Dotfile managers (stow, chezmoi, a dotfiles repo)
/// keep it as a symbolic link, and the atomic write's rename replaced the LINK with a regular file,
/// silently cutting Codex's config off from the user's dotfiles. A link is written through to the file it
/// names (resolved whole, so a chain of links lands on the real file, and the temp file is made beside
/// it); a link to nothing is an error, never replaced. Reads already follow the link, so this changes no
/// file the engine trusts.
///
/// # Errors
///
/// The resolution's error for a link that names nothing (or a loop).
pub fn config_toml_write_path(path: &Path) -> std::io::Result<Cow<'_, Path>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path).map(Cow::Owned),
        _ => Ok(Cow::Borrowed(path)),
    }
}

/// What the self-repair did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyRepairOutcome {
    /// Nothing to do: no `config.toml`, or nomo's notify is already stable.
    Unchanged,
    /// Rewritten to the stable form (backup taken on the first change).
    Repaired,
    /// Something it refuses to touch: an unparseable notify, or one nomo did not write.
    Refused,
}

/// `repairNotifyWiring`: re-point a stale nomo `notify` at the version-stable shim. Idempotent and
/// fail-open: every error is a value, because this runs inside a hook.
pub fn repair_notify_wiring(home: Option<&str>, codex_home: &str) -> NotifyRepairOutcome {
    let Some(home) = home.filter(|h| !h.is_empty()) else {
        return NotifyRepairOutcome::Unchanged;
    };
    let program = nomo_notify_program(home);
    let toml_path = format!("{codex_home}/config.toml");
    let Ok(toml) = fsx::read_limited_following(Path::new(&toml_path), CONFIG_TOML_READ_LIMIT)
    else {
        return NotifyRepairOutcome::Unchanged;
    };
    if !toml_may_need_notify_repair(&toml, &program) {
        return NotifyRepairOutcome::Unchanged;
    }
    let NotifyLine::Array(current) = parse_notify_from_toml(&toml) else {
        return NotifyRepairOutcome::Refused;
    };
    if !array_references_nomo_notify(&current) {
        return NotifyRepairOutcome::Refused;
    }
    let next = wire_notify_array(Some(&current), &program);
    if next == current {
        return NotifyRepairOutcome::Unchanged;
    }
    let Ok(target) = config_toml_write_path(Path::new(&toml_path)) else {
        return NotifyRepairOutcome::Refused;
    };
    // Keep the file's own permission bits (it may hold MCP API keys): the atomic rename would not.
    #[cfg(unix)]
    let mode = std::fs::metadata(&toml_path).map_or(0o600, |m| m.permissions().mode() & 0o777);
    // No permission bits on Windows: the mode is unused there, and the file inherits its folder's access list.
    #[cfg(windows)]
    let mode = fsx::MODE_OWNER_ONLY;
    // One-time backup under the pair flow's name, never overwritten: the first version nomo ever changed.
    let backup = format!("{toml_path}.bak-nomo");
    if std::fs::read(&backup).is_err()
        && fsx::atomic_write(Path::new(&backup), toml.as_bytes(), Some(mode)).is_err()
    {
        return NotifyRepairOutcome::Refused;
    }
    match fsx::atomic_write(
        &target,
        replace_notify_in_toml(&toml, &next).as_bytes(),
        Some(mode),
    ) {
        Ok(()) => NotifyRepairOutcome::Repaired,
        Err(_) => NotifyRepairOutcome::Refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn unwrap_and_wire_are_idempotent() {
        let p = "/h/.config/cc-status/hook-shim.sh";
        let legacy = v(&[
            "/old/1.7.8/scripts/notify-chain.sh",
            "/old/dist/codex-notify.mjs",
            "--",
            "say",
            "hi",
        ]);
        let wired = wire_notify_array(Some(&legacy), p);
        assert_eq!(wired, v(&[p, "codex-notify", "--", "say", "hi"]));
        assert_eq!(wire_notify_array(Some(&wired), p), wired);
        assert_eq!(wire_notify_array(None, p), v(&[p, "codex-notify"]));
        assert_eq!(unwrap_notify(&v(&[p, "codex-notify"])), None);
        // A host that re-embeds our chain: back to itself → the pair is dropped.
        let host = v(&[
            "/sky",
            "--previous-notify",
            &format!(r#"["{p}","codex-notify","--","/sky"]"#),
        ]);
        assert_eq!(unwrap_notify(&host), Some(v(&["/sky"])));
        // Re-embedded around another program: kept, holding only that program.
        let other = v(&[
            "/sky",
            "--previous-notify",
            &format!(r#"["{p}","codex-notify","--","say"]"#),
        ]);
        assert_eq!(
            unwrap_notify(&other),
            Some(v(&["/sky", "--previous-notify", r#"["say"]"#]))
        );
        let broken = v(&["/sky", "--previous-notify", "hook-shim.sh codex-notify {"]);
        assert_eq!(unwrap_notify(&broken), Some(v(&["/sky"])));
    }

    #[test]
    fn toml_lines() {
        assert_eq!(
            parse_notify_from_toml("a = 1\n[t]\nnotify = [\"x\"]"),
            NotifyLine::Absent
        );
        assert_eq!(
            parse_notify_from_toml("notify = [\"a\", \"b\"]  "),
            NotifyLine::Array(v(&["a", "b"]))
        );
        assert_eq!(
            parse_notify_from_toml("notify = [\"a\"] # c"),
            NotifyLine::Unparseable
        );
        assert_eq!(
            parse_notify_from_toml("notify = [1]"),
            NotifyLine::Unparseable
        );
        let arr = v(&["p", "codex-notify"]);
        assert_eq!(
            replace_notify_in_toml("x = 1\nnotify = []\n[t]", &arr),
            "x = 1\nnotify = [\"p\",\"codex-notify\"]\n[t]"
        );
        assert_eq!(
            replace_notify_in_toml("x = 1\n[t]\ny=2", &arr),
            "x = 1\nnotify = [\"p\",\"codex-notify\"]\n\n[t]\ny=2"
        );
        assert_eq!(
            replace_notify_in_toml("x = 1", &arr),
            "x = 1\nnotify = [\"p\",\"codex-notify\"]\n"
        );
        assert_eq!(
            replace_notify_in_toml("", &arr),
            "notify = [\"p\",\"codex-notify\"]\n"
        );
    }

    #[test]
    fn the_gate() {
        let p = "/h/.config/cc-status/hook-shim.sh";
        assert!(toml_may_need_notify_repair(
            "notify = [\"/v/notify-chain.sh\"]",
            p
        ));
        assert!(!toml_may_need_notify_repair("notify = [\"say\"]", p));
        assert!(!toml_may_need_notify_repair(
            &format!("notify = [\"{p}\",\"codex-notify\"]"),
            p
        ));
        assert!(toml_may_need_notify_repair(
            "notify = [\"/other/.config/cc-status/hook-shim.sh\"]",
            p
        ));
        let escaped = format!(
            "notify = [\"/sky\",\"--previous-notify\",\"[\\\\\"{}\\\\\"]\"]",
            p.replace('/', "\\/")
        );
        assert!(!toml_may_need_notify_repair(&escaped, p), "{escaped}");
    }

    #[cfg(unix)] // Windows: file modes, not built yet
    #[test]
    fn repair_on_disk() {
        let dir = crate::base::fsx::testdir::TestDir::new("notify");
        let codex_home = dir.path().join("codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        let toml_path = codex_home.join("config.toml");
        let original = "model = \"x\"\nnotify = [\"/old/notify-chain.sh\",\"/old/codex-notify.mjs\",\"--\",\"say\",\"hi\"]\n[t]\n";
        std::fs::write(&toml_path, original).unwrap();
        std::fs::set_permissions(&toml_path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let home = dir.path().to_str().unwrap();
        let ch = codex_home.to_str().unwrap();
        assert_eq!(
            repair_notify_wiring(Some(home), ch),
            NotifyRepairOutcome::Repaired
        );
        let repaired = std::fs::read_to_string(&toml_path).unwrap();
        assert!(repaired.contains(&format!("notify = [\"{home}/.config/cc-status/hook-shim.sh\",\"codex-notify\",\"--\",\"say\",\"hi\"]")), "{repaired}");
        assert_eq!(
            std::fs::metadata(&toml_path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            std::fs::read_to_string(codex_home.join("config.toml.bak-nomo")).unwrap(),
            original
        );
        assert_eq!(
            repair_notify_wiring(Some(home), ch),
            NotifyRepairOutcome::Unchanged
        );
        std::fs::write(&toml_path, "notify = [\"say\"]\n").unwrap();
        assert_eq!(
            repair_notify_wiring(Some(home), ch),
            NotifyRepairOutcome::Unchanged
        );
        assert_eq!(
            repair_notify_wiring(None, ch),
            NotifyRepairOutcome::Unchanged
        );
    }

    fn strings(v: &serde_json::Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_owned())
            .collect()
    }

    /// `ledger-notify-wire`: TS `unwrapNotify`, `wireNotifyArray`, `parseNotifyFromToml` and
    /// `tomlMayNeedNotifyRepair`, dispatched on the row name's prefix before `/`.
    #[test]
    fn ledger_notify_wire_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-notify-wire.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let got = match name.split('/').next() {
                Some("unwrapNotify") => serde_json::json!(unwrap_notify(&strings(a))),
                Some("wireNotifyArray") => {
                    let existing = (!a["existing"].is_null()).then(|| strings(&a["existing"]));
                    serde_json::json!(wire_notify_array(
                        existing.as_deref(),
                        str_at(a, "/program")
                    ))
                }
                Some("parseNotifyFromToml") => match parse_notify_from_toml(a.as_str().unwrap()) {
                    NotifyLine::Absent => serde_json::json!({ "present": false, "value": null }),
                    NotifyLine::Array(v) => serde_json::json!({ "present": true, "value": v }),
                    NotifyLine::Unparseable => {
                        serde_json::json!({ "present": true, "value": null })
                    }
                },
                Some("tomlMayNeedNotifyRepair") => {
                    toml_may_need_notify_repair(str_at(a, "/toml"), str_at(a, "/program")).into()
                }
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
        assert_eq!(
            nomo_notify_program("/Users/karrix"),
            "/Users/karrix/.config/cc-status/hook-shim.sh",
            "the vectors' program"
        );
    }

    /// HK-140: `unwrapNotify` (notify-wire.test.ts › unwrapNotify, all 9) plus the case the TS doc names
    /// and no test pinned: a nomo-referencing `--previous-notify` that unwraps to NOTHING drops the pair.
    #[test]
    fn unwrap_notify_cases() {
        const CHAIN: &str = "/p/1.7.8/scripts/notify-chain.sh";
        const MJS: &str = "/p/1.7.8/dist/codex-notify.mjs";
        const SKY: &str = "/Apps/Sky.app/SkyComputerUseClient";
        let host = v(&[SKY, "turn-ended"]);
        let with_prev = |embedded: &str| v(&[SKY, "turn-ended", "--previous-notify", embedded]);
        let json = |items: &[&str]| to_js_json(&v(items)).unwrap();

        assert_eq!(unwrap_notify(&host), Some(host.clone()), "non-nomo passes");
        assert_eq!(
            unwrap_notify(&v(&[CHAIN, MJS])),
            None,
            "nomo-only wraps nothing"
        );
        assert_eq!(
            unwrap_notify(&v(&[CHAIN, MJS, "--", SKY, "turn-ended"])),
            Some(host.clone())
        );
        assert_eq!(
            unwrap_notify(&v(&[CHAIN, MJS, "--", CHAIN, MJS, "--", SKY, "turn-ended"])),
            Some(host.clone()),
            "double wrap collapses"
        );
        assert_eq!(
            unwrap_notify(&with_prev(&json(&[CHAIN, MJS, "--", SKY, "turn-ended"]))),
            Some(host.clone()),
            "reduces to the host command: dropped"
        );
        assert_eq!(
            unwrap_notify(&with_prev(&json(&[CHAIN, MJS, "--", "/bin/other", "arg"]))),
            Some(with_prev(&json(&["/bin/other", "arg"]))),
            "a different command is re-embedded, unwrapped"
        );
        let foreign = json(&["/usr/bin/say", "done"]);
        assert_eq!(
            unwrap_notify(&with_prev(&foreign)),
            Some(with_prev(&foreign)),
            "a non-nomo embed is left alone"
        );
        assert_eq!(
            unwrap_notify(&with_prev("[notify-chain.sh oops")),
            Some(host.clone()),
            "unparseable: dropped"
        );
        // Reduces to nothing: a nomo-only chain, or one whose `--` wraps nothing.
        for nothing in [json(&[CHAIN, MJS]), json(&[CHAIN, MJS, "--"])] {
            assert_eq!(
                unwrap_notify(&with_prev(&nothing)),
                Some(host.clone()),
                "{nothing}"
            );
        }
        let innermost = json(&[
            "/u/.codex/.tmp/marketplaces/nomo/plugin/scripts/notify-chain.sh",
            "/u/.codex/.tmp/marketplaces/nomo/plugin/dist/codex-notify.mjs",
            "--",
            SKY,
            "turn-ended",
        ]);
        let middle = json(&[
            CHAIN,
            MJS,
            "--",
            SKY,
            "turn-ended",
            "--previous-notify",
            &innermost,
        ]);
        assert_eq!(
            unwrap_notify(&v(&[
                CHAIN,
                MJS,
                "--",
                SKY,
                "turn-ended",
                "--previous-notify",
                &middle
            ])),
            Some(host),
            "the observed triple nest"
        );
    }
}
