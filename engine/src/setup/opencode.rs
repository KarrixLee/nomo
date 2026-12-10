//! `nomo setup opencode-install`: the OpenCode side of Nomo, the plugin stub + the /nomo-* slash commands.
//! The port of plugin/scripts/opencode-install.sh (NOM-340), same flags, files and messages. Moved to Rust
//! because OpenCode is one of the Windows agents (NOM-331), where no bash can be assumed. The old path stays
//! as a short forwarder to the binary beside it: a 2.5.5/2.5.6 engine's `/nomo-update` runs `<root>/scripts/opencode-install.sh`
//! after it pulls.
//!
//! OpenCode has no marketplace: it auto-discovers `{plugin,plugins}/*.{ts,js}` inside its config folders and
//! `import()`s what it finds. So the install is one generated file per artifact:
//! - A STUB, NOT A COPY: `~/.config/opencode/plugins/nomo.js` re-exports this folder's `dist/opencode.js`, so
//!   the bundle executes from dist/ (it finds its siblings there) and an update of the folder is an upgrade.
//! - THE COMMANDS NEED THE ROOT BAKED IN: a command file is a plain prompt template with no notion of which
//!   plugin shipped it, so the templates in ../opencode-commands carry `__NOMO_ROOT__` and it is replaced on
//!   the way in. Which is why `/nomo-update` re-runs this after it pulls.
//!
//! LOUD ON FAILURE, unlike the hooks: a silent success that installed nothing is the worst outcome of a
//! command the user typed on purpose, so every error is a message on stderr and a non-zero exit.
//!
//!   nomo setup opencode-install              global: `$XDG_CONFIG_HOME/opencode` (~/.config/opencode)
//!   nomo setup opencode-install --project    this repo only: ./.opencode
//!   nomo setup opencode-install --force      overwrite files this did not write
//!
//! WINDOWS (NOM-334): OpenCode reads the same `$XDG_CONFIG_HOME/opencode`, else `<profile>\.config\opencode`
//! (its `global-roots.ts`: `XDG_CONFIG_HOME || path.join(os.homedir(), ".config")`). The stub names the bundle
//! as a file URL with `/` separators ([`OPENCODE_STUB_URL`]). No command files: their templates are POSIX shell
//! that runs `scripts/run.sh`, which refuses Git Bash (NOM-305), so `npx nomo-ai pair|status|…` stands in.

use std::fs;
use std::path::Path;

use super::out::Out;
use crate::base::jsstr::is_js_line_terminator;
use crate::base::paths::{home_text, node, opencode_stub_target, opencode_stub_url, process_env};

/// Carried by every file this writes, so a re-run can tell "mine, refresh it" from "someone else's nomo.js".
/// Never change it without a migration.
pub const MARK: &str = "nomo-opencode-install";
/// What proves a stub is ours (also adopts the hand-written stub from the old README instructions).
pub const STUB_PROOF: &str = "dist/opencode.js";

struct Leg {
    out: Out,
    force: bool,
}

impl Leg {
    fn say(&self, line: &str) {
        self.out.say(&format!("opencode-install: {line}"));
    }
    fn fail<T>(&self, msg: &str) -> Result<T, i32> {
        self.out.err(&format!("opencode-install: {msg}"));
        Err(1)
    }

    /// Refuse to overwrite a same-named file this did not write. `proof` is what proves ownership.
    fn claim(&self, dest: &str, proof: &str) -> Result<(), i32> {
        if !Path::new(dest).exists() {
            return Ok(());
        }
        if super::read_text(dest).is_some_and(|t| t.contains(proof)) {
            return Ok(());
        }
        if self.force {
            self.say(&format!("overwriting unrecognized {dest} (--force)"));
            return Ok(());
        }
        self.fail(&format!(
            "{dest} already exists and was not written by this script — move it aside, or re-run with --force"
        ))
    }
}

fn usage(out: Out, to_err: bool) {
    let lines = [
        "usage: nomo setup opencode-install [--project] [--force]",
        "  --project   install into ./.opencode instead of the global OpenCode config dir",
        "  --force     overwrite same-named files this script did not write",
    ];
    for l in lines {
        if to_err {
            out.err(l);
        } else {
            out.say(l);
        }
    }
}

/// `nomo setup opencode-install <args>` for the plugin folder `root`.
pub fn main(out: Out, root: &str, args: &[String]) -> i32 {
    let mut project = false;
    let mut force = false;
    for a in args {
        match a.as_str() {
            "--project" => project = true,
            "--force" => force = true,
            "-h" | "--help" => {
                usage(out, false);
                return 0;
            }
            other => {
                out.err(&format!("opencode-install: unknown argument: {other}"));
                usage(out, true);
                return 2;
            }
        }
    }
    let leg = Leg { out, force };
    match run(&leg, root, project) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

fn io_fail(leg: &Leg, what: &str, e: &std::io::Error) -> i32 {
    leg.out
        .err(&format!("opencode-install: could not write {what}: {e}"));
    1
}

fn run(leg: &Leg, root: &str, project: bool) -> Result<(), i32> {
    if root.is_empty() {
        return leg.fail("could not resolve the plugin root from this program's location");
    }
    if cfg!(windows) && is_unc(root) {
        return leg.fail(&format!(
            "the plugin folder is on a network share ({root}), which the OpenCode stub cannot name — put ~/.nomo on a local drive"
        ));
    }
    // Windows: `C:/…` with `/` (the canonical `\\?\C:\…` the root comes as, made plain), as the URL needs it.
    let root = &js_root(root, cfg!(windows));
    // The stub is a JS string literal after a `//` comment and the commands are baked shell: a path holding a
    // quote, a backslash or a line break (JavaScript's four, U+2028/U+2029 included: either ends the comment
    // and runs the rest) would produce a file that parses as something else, so refuse rather than generate it.
    // In the Windows file URL `?` means something else too (`%` and `#` are encoded).
    if unquotable(root, cfg!(windows)) {
        return leg.fail(&format!(
            "the plugin path contains a character or line break that cannot be quoted safely: {root}"
        ));
    }
    let bundle = format!("{root}/dist/opencode.js");
    let templates = format!("{root}/opencode-commands");
    if !Path::new(&bundle).is_file() {
        return leg.fail(&format!(
            "{bundle} is missing — run 'bun build.ts' from the repo root first"
        ));
    }
    if !Path::new(&templates).is_dir() {
        return leg.fail(&format!(
            "{templates} is missing — this does not look like a nomo plugin directory"
        ));
    }
    let config_dir = if project {
        format!("{}/.opencode", working_folder())
    } else {
        // xdg-basedir, exactly as OpenCode resolves Global.Path.config.
        let base = process_env("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| format!("{}/.config", home_text(&process_env)));
        format!("{base}/opencode")
    };

    let stub = write_stub(leg, root, &bundle, &config_dir)?;
    if cfg!(windows) {
        leg.say(&format!("plugin   -> {stub}"));
        leg.say(&format!("            re-exports {bundle}"));
        leg.say(&format!(
            "no /nomo-* commands on Windows: run `{} pair` (or status, reset, unpair) from any terminal",
            crate::commands::NOMO_AI
        ));
        leg.say("restart OpenCode to pick it up (plugins are imported once at server start; there is no hot reload).");
        return Ok(());
    }
    install_commands(leg, root, &templates, &bundle, &stub, &config_dir, project)
}

/// The plugin root as the stub names it: on Windows (`windows`) in Node's plain form, `C:/Users/…` (no verbatim
/// `\\?\` prefix, `/` separators); elsewhere as given.
fn js_root(root: &str, windows: bool) -> String {
    if windows {
        node::normalize(root)
    } else {
        root.to_owned()
    }
}

/// A Windows network path: `\\server\share\…`, or its verbatim form `\\?\UNC\server\share\…` (what
/// `canonicalize` returns for one). [`js_root`] makes only drive paths plain.
fn is_unc(root: &str) -> bool {
    match root.strip_prefix(r"\\?\") {
        Some(rest) => rest
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case(r"UNC\")),
        None => root.starts_with(r"\\") || root.starts_with("//"),
    }
}

/// A root the stub (or a baked command) cannot hold as written. On Windows (`windows`) also `?`, a URL's
/// query, which Bun's loader does not take back even encoded (and no Windows file name holds); `%` and `#`
/// are encoded instead ([`opencode_stub_url`]).
fn unquotable(root: &str, windows: bool) -> bool {
    root.contains(['"', '\\', '$', '`'])
        || root.contains(is_js_line_terminator)
        || (windows && root.contains('?'))
}

/// The folder this runs in, as the old script's `$PWD`: the shell keeps an inherited `PWD` (its symlinks
/// spelled as the user typed them) only while it names the real working folder, else it takes the real one.
/// A parent that changed folder before starting us (`/nomo-update` for a project install) leaves its own
/// `PWD` behind, which must not win.
fn working_folder() -> String {
    let here = std::env::current_dir().ok();
    let same = |p: &str| {
        here.as_ref()
            .is_some_and(|h| fs::canonicalize(p).ok() == fs::canonicalize(h).ok())
    };
    match process_env("PWD") {
        Some(pwd) if !pwd.is_empty() && same(&pwd) => pwd,
        _ => here.map_or_else(String::new, |h| h.to_string_lossy().into_owned()),
    }
}

/// The stub, verified by reading it back, and the superseded `plugin/nomo.js` gone.
fn write_stub(leg: &Leg, root: &str, bundle: &str, config_dir: &str) -> Result<String, i32> {
    let stub = format!("{config_dir}/plugins/nomo.js");
    leg.claim(&stub, STUB_PROOF)?;
    fs::create_dir_all(format!("{config_dir}/plugins")).map_err(|e| io_fail(leg, &stub, &e))?;
    fs::write(&stub, stub_text(root, bundle, cfg!(windows)))
        .map_err(|e| io_fail(leg, &stub, &e))?;
    // VERIFY THE STUB, not our own variables: read the path back out of the file just written.
    let written = fs::read_to_string(&stub).unwrap_or_default();
    let Some(resolved) = opencode_stub_target(&written) else {
        return leg.fail(&format!(
            "wrote {stub} but could not read the export target back out of it"
        ));
    };
    if !Path::new(&*resolved).is_file() {
        return leg.fail(&format!(
            "{stub} points at {resolved}, which does not exist"
        ));
    }

    // UPGRADE MIGRATION: until 2026-08-19 the stub was `plugin/nomo.js`; OpenCode loads BOTH names, so an
    // upgraded machine would run two copies. Only a stub that re-exports our bundle is removed.
    let legacy = format!("{config_dir}/plugin/nomo.js");
    if Path::new(&legacy).is_file()
        && super::read_text(&legacy).is_some_and(|t| t.contains(STUB_PROOF))
    {
        match fs::remove_file(&legacy) {
            Ok(()) => {
                // Only if it held nothing else: a folder with the user's own plugins stays, by design.
                let _ = fs::remove_dir(format!("{config_dir}/plugin"));
                leg.say(&format!(
                    "removed the superseded stub at {legacy} (it would have loaded a second copy)"
                ));
            }
            Err(e) => leg.say(&format!(
                "could not remove the superseded stub at {legacy}: {e} — remove it by hand, or OpenCode loads Nomo twice"
            )),
        }
    }
    Ok(stub)
}

/// The stub: the marker line, then the re-export of `bundle` (on Windows, `windows`, as a file URL).
fn stub_text(root: &str, bundle: &str, windows: bool) -> String {
    if windows {
        format!(
            "// {MARK} — regenerate with {} --opencode\nexport {{ default }} from \"{}\";\n",
            crate::commands::NOMO_AI,
            opencode_stub_url(bundle)
        )
    } else {
        format!(
            "// {MARK} — regenerate with {root}/scripts/opencode-install.sh\nexport {{ default }} from \"{bundle}\";\n"
        )
    }
}

/// Every command template, the root baked in, then the summary.
fn install_commands(
    leg: &Leg,
    root: &str,
    templates: &str,
    bundle: &str,
    stub: &str,
    config_dir: &str,
    project: bool,
) -> Result<(), i32> {
    let commands = format!("{config_dir}/commands");
    fs::create_dir_all(&commands).map_err(|e| io_fail(leg, &commands, &e))?;
    let mut installed = String::new();
    for file in super::dir_names(templates) {
        // The shell glob `*.md`: exactly that suffix, as the old script matched it.
        let Some(name) = file.strip_suffix(".md") else {
            continue;
        };
        let template = format!("{templates}/{file}");
        if !Path::new(&template).is_file() {
            continue;
        }
        let dest = format!("{commands}/{name}.md");
        leg.claim(&dest, MARK)?;
        // `$(cat template)` drops trailing newlines; the marker is APPENDED here, never carried in a template.
        let body = super::read_text(&template).unwrap_or_default();
        let body = body.trim_end_matches('\n').replace("__NOMO_ROOT__", root);
        fs::write(&dest, format!("{body}\n\n<!-- {MARK} -->\n"))
            .map_err(|e| io_fail(leg, &dest, &e))?;
        // Read the RESULT back: a template that lost its placeholder installs a command that fails later.
        if !super::read_text(&dest).is_some_and(|t| t.contains(root)) {
            return leg.fail(&format!(
                "{dest} names no plugin path — {template} is missing its __NOMO_ROOT__ placeholder"
            ));
        }
        installed.push_str(" /");
        installed.push_str(name);
    }
    if installed.is_empty() {
        return leg.fail(&format!("no command templates found in {templates}"));
    }

    leg.say(&format!("plugin   -> {stub}"));
    leg.say(&format!("            re-exports {bundle}"));
    leg.say(&format!("commands ->{installed}"));
    leg.say(&format!("            in {commands}/"));
    if project {
        let cwd = config_dir.strip_suffix("/.opencode").unwrap_or(config_dir);
        leg.say(&format!(
            "project scope — this install only applies under {cwd}"
        ));
    }
    leg.say("restart OpenCode to pick it up (plugins are imported once at server start; there is no hot reload).");
    leg.say("then run /nomo-status — or /nomo-pair if this computer has never been paired.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Windows stub re-exports a file URL of the `/` root, under the marker; refused there: what a URL reads
    /// differently. A profile with a space and Korean letters is fine (the URL parser encodes them itself).
    #[test]
    fn the_windows_stub_is_a_file_url_with_percent_and_hash_encoded() {
        let root = "C:/Users/김 철수/.nomo/plugin";
        let text = stub_text(root, &format!("{root}/dist/opencode.js"), true);
        assert!(
            text.starts_with(&format!("// {MARK} — regenerate with ")),
            "{text}"
        );
        assert!(text.ends_with(
            "\nexport { default } from \"file:///C:/Users/김 철수/.nomo/plugin/dist/opencode.js\";\n"
        ));
        assert!(!unquotable(root, true));
        for bad in ["C:/a?b", "C:\\a", "C:/a\"b"] {
            assert!(unquotable(bad, true), "{bad}");
        }
        // `%` and `#` are encoded, not refused.
        let odd = "C:/Users/a#1 50%/.nomo/plugin";
        assert!(!unquotable(odd, true));
        assert!(
            stub_text(odd, &format!("{odd}/dist/opencode.js"), true).ends_with(
                "from \"file:///C:/Users/a%231 50%25/.nomo/plugin/dist/opencode.js\";\n"
            )
        );
        // Elsewhere `%`, `#` and `?` stay allowed, as they always were.
        assert!(!unquotable("/h/a#b%c?d", false));
    }

    #[test]
    fn network_roots_are_told_apart_from_drive_roots() {
        for unc in [
            r"\\?\UNC\srv\share\u\.nomo\plugin",
            r"\\?\unc\srv\s",
            r"\\srv\share\x",
            "//srv/share/x",
        ] {
            assert!(is_unc(unc), "{unc}");
        }
        for local in [
            r"\\?\C:\Users\u\.nomo\plugin",
            "C:/Users/u",
            "/home/u/.nomo/plugin",
        ] {
            assert!(!is_unc(local), "{local}");
        }
    }

    /// The canonical root Windows hands over (`\\?\C:\…`) becomes Node's plain `C:/…`.
    #[cfg(windows)]
    #[test]
    fn the_windows_root_is_made_plain() {
        assert_eq!(
            js_root(r"\\?\C:\Users\김 철수\.nomo\plugin", true),
            "C:/Users/김 철수/.nomo/plugin"
        );
        assert_eq!(
            js_root(r"C:\Users\me/.nomo/plugin", true),
            "C:/Users/me/.nomo/plugin"
        );
    }
}
