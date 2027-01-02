//! `nomo setup pair|status|reset|unpair|usage|approvals` and the short `nomo` command.
//!
//! The commands run the same plugin entries the agents' slash commands run (/nomo-cc:pair, $nomo-reset,
//! /nomo-status…), for a person in any folder: each finds the INSTALLED copy the way the rest of the plugin
//! does and runs its entry through that copy's run.sh. Pairing, sessions and the watchdog are one shared state
//! folder per computer, so one reset or pairing here covers every agent.
//!
//! The short command: `nomo pair` instead of `bunx nomo-ai pair`, by installing the npm package globally (its
//! second bin is `nomo`, the same bootstrap). Never `bunx nomo` / `npx nomo`: that npm package is someone
//! else's. No sudo, ever.

use std::path::Path;
use std::process::Command;

use super::agents::{AgentId, strings};
use super::ctx::{Ctx, RunOpts};
use crate::base::paths::process_env;
use crate::hold::approvals::{Switch, TYPED_USAGE};

/// The commands, and which entry each runs with which arguments. `pair code` is the typeable-code form.
pub fn command_entry(name: &str, rest: &[String]) -> Option<(&'static str, Vec<String>)> {
    match name {
        "pair" => Some(if rest.first().is_some_and(|a| a == "code") {
            let mut args = vec!["--show-code".to_owned()];
            args.extend(rest.iter().skip(1).cloned());
            ("pair", args)
        } else {
            ("pair", rest.to_vec())
        }),
        "status" => Some(("status-cmd", rest.to_vec())),
        "reset" => Some(("reset", rest.to_vec())),
        "unpair" => Some(("unpair", rest.to_vec())),
        "usage" => Some(("usage", rest.to_vec())),
        "approvals" => Switch::typed(rest).map(|w| ("cc-permission", vec![w.to_owned()])),
        // Nomo Desktop's self-update: Windows only, where the install folder is (NOM-368).
        "update" if cfg!(windows) => Some(("update", rest.to_vec())),
        _ => None,
    }
}

/// A plugin copy's version from its own manifest; "" when unreadable.
pub fn plugin_version(root: &str) -> String {
    [".claude-plugin", ".codex-plugin"]
        .iter()
        .find_map(|m| {
            super::read_text(&format!("{root}/{m}/plugin.json"))
                .and_then(|t| crate::base::json::parse_object(&t))
                .and_then(|o| o.get("version").and_then(|v| v.as_str()).map(str::to_owned))
        })
        .unwrap_or_default()
}

/// Is version `a` strictly newer than `b`? Numeric per component; equal numbers: a release outranks its
/// prerelease (as the shim).
#[expect(
    clippy::many_single_char_names,
    reason = "a and b compared part by part: the names are the maths"
)]
pub fn version_newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> {
        v.split(['-', '+'])
            .next()
            .unwrap_or_default()
            .split('.')
            .map(|n| {
                if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) {
                    n.parse().unwrap_or(0)
                } else {
                    0
                }
            })
            .collect()
    };
    let (x, y) = (parts(a), parts(b));
    for i in 0..x.len().max(y.len()).max(3) {
        let (p, q) = (
            x.get(i).copied().unwrap_or(0),
            y.get(i).copied().unwrap_or(0),
        );
        if p != q {
            return p > q;
        }
    }
    !a.contains('-') && b.contains('-')
}

impl Ctx {
    /// Every installed copy the hook shim would launch, plus `~/.nomo`, in tie-break order: the stamp root
    /// (ABSOLUTE only), `~/.nomo/plugin`, then each host's cache
    /// (`~/.codex|.claude/plugins/cache/<marketplace>/<nomo|nomo-cc>/<version>/`, skipping a Codex
    /// `.orphaned_at` folder).
    fn installed_roots(&self) -> Vec<String> {
        let mut roots = Vec::new();
        if let Some(stamp) = super::read_text(&format!("{}/hook-shim.stamp", self.cc_dir())) {
            // `/^\S+\s+(\/.*)$/`
            let t = stamp.trim();
            if let Some((rev, rest)) = t.split_once(char::is_whitespace)
                && !rev.is_empty()
            {
                let root = rest.trim_start();
                if root.starts_with('/') && !root.contains('\n') {
                    roots.push(root.to_owned());
                }
            }
        }
        roots.push(self.plugin());
        for (host, plugin) in [(".codex", "nomo"), (".claude", "nomo-cc")] {
            let cache = format!("{}/{host}/plugins/cache", self.home);
            for mp in super::dir_names(&cache) {
                for v in super::dir_names(&format!("{cache}/{mp}/{plugin}")) {
                    let root = format!("{cache}/{mp}/{plugin}/{v}");
                    if !Path::new(&format!("{root}/.orphaned_at")).exists() {
                        roots.push(root);
                    }
                }
            }
        }
        roots
    }

    /// The copy that runs `entry`: the HIGHEST plugin version among the installed roots with `scripts/run.sh`
    /// and `dist/<entry>.mjs` (the first on a tie). An older copy may lack what the command is for.
    /// Windows (NOM-331): the install folder's engine itself, which runs every command (no run.sh there).
    pub fn installed_entry(&self, entry: &str) -> Option<String> {
        if cfg!(windows) {
            return super::windows::installed_engine().map(|e| e.to_string_lossy().into_owned());
        }
        let version = |root: &str| {
            let v = plugin_version(root);
            if v.is_empty() {
                root.rsplit('/').next().unwrap_or_default().to_owned()
            } else {
                v
            }
        };
        self.installed_roots()
            .into_iter()
            .filter(|root| {
                Path::new(&format!("{root}/scripts/run.sh")).exists()
                    && Path::new(&format!("{root}/dist/{entry}.mjs")).exists()
            })
            .reduce(|best, next| {
                if version_newer(&version(&next), &version(&best)) {
                    next
                } else {
                    best
                }
            })
    }

    /// Run one command with the terminal attached; its output and exit status are the command's.
    pub fn run_command(&self, name: &str, rest: &[String]) -> i32 {
        if rest.iter().any(|a| a == "-h" || a == "--help") {
            self.say(&self.usage());
            return 0;
        }
        let Some((entry, args)) = command_entry(name, rest) else {
            self.err(TYPED_USAGE); // only `approvals` is picky about its words
            return 2;
        };
        let Some(root) = self.installed_entry(entry) else {
            self.err(&format!(
                "nomo-ai: Nomo is not installed on this computer yet — run `{}` first.",
                self.runner
            ));
            return 1;
        };
        // Windows: `<engine> <entry>`; elsewhere `<root>/scripts/run.sh <root>/dist/<entry>.mjs`.
        let (program, lead) = if cfg!(windows) {
            (root, entry.to_owned())
        } else {
            (
                format!("{root}/scripts/run.sh"),
                format!("{root}/dist/{entry}.mjs"),
            )
        };
        let exec = |extra: &[String]| -> i32 {
            match Command::new(&program)
                .arg(&lead)
                .args(extra)
                .stdout(self.out.child_stdout())
                .status()
            {
                Ok(s) => s.code().unwrap_or(1),
                Err(e) => {
                    self.err(&format!("nomo-ai: could not run {program}: {e}"));
                    1
                }
            }
        };
        let code = exec(&args);
        // `pair` = start, then wait for the scan, unless the caller already chose a step.
        if name == "pair"
            && code == 0
            && !args
                .iter()
                .any(|a| a == "wait" || a == "wire-notify" || a == "--check")
        {
            let waited = exec(&strings(&["wait"]));
            // Codex's $nomo-pair also wires its `notify` backstop; pairing from here does the same.
            if waited == 0
                && self.installed(AgentId::Codex).yes()
                && exec(&strings(&["wire-notify"])) != 0
            {
                self.say(&self.dim(
                    "Codex's notify backstop was not wired — $nomo-pair in Codex retries it.",
                ));
            }
            return waited;
        }
        code
    }

    /// Is this computer already paired? (`parse_config`'s rule: a completed config.json carries url,
    /// pairingId, pcSecret and e2eKeyB64; a pending one has no e2eKeyB64.)
    pub fn is_paired(&self) -> bool {
        super::read_text(&format!("{}/config.json", self.cc_dir()))
            .and_then(|t| crate::base::json::parse_object(&t))
            .is_some_and(|c| {
                ["url", "pairingId", "pcSecret", "e2eKeyB64"]
                    .iter()
                    .all(|k| c.get(*k).is_some_and(serde_json::Value::is_string))
            })
    }

    /// Why the engine of the plugin folder `root` cannot run here, or `None` when it can (a copy without bin/
    /// is a 2.5.4-or-older TypeScript copy with nothing to report). Hooks never say this themselves.
    pub fn engine_problem(root: &str) -> Option<String> {
        if !Path::new(&format!("{root}/bin")).exists() {
            return None;
        }
        let Some(name) = super::ctx::engine_name() else {
            return Some(no_engine_line());
        };
        let file = format!("{root}/bin/{name}");
        if !Path::new(&file).exists() {
            return Some(no_engine_line());
        }
        if !super::executable(Path::new(&file)) {
            return Some(format!(
                "the Nomo engine cannot run: {file}\n  Reinstall, or make it executable: chmod +x '{file}'"
            ));
        }
        None
    }

    /// bun when this run came from bun (the bootstrap's runtime, or bunx's user agent), else npm.
    pub fn global_install_cmd(remove: bool) -> Vec<String> {
        let bun = process_env("NOMO_AI_RUNTIME").is_some_and(|r| r.starts_with("bun "))
            || process_env("npm_config_user_agent").is_some_and(|ua| ua.starts_with("bun/"))
            || (!Self::has_program("npm") && Self::has_program("bun"));
        if bun {
            strings(&[
                "bun",
                if remove { "remove" } else { "add" },
                "-g",
                "nomo-ai",
            ])
        } else {
            strings(&[
                "npm",
                if remove { "uninstall" } else { "install" },
                "-g",
                "nomo-ai",
            ])
        }
    }

    /// The folder the package manager links global commands into, for the not-on-PATH line.
    fn global_bin_dir(pm: &str) -> String {
        let args: &[&str] = if pm == "bun" {
            &["pm", "bin", "-g"]
        } else {
            &["prefix", "-g"]
        };
        let out = crate::base::program::find_program(pm, &process_env)
            .ok()
            .and_then(|p| {
                Command::new(p)
                    .args(args)
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output()
                    .ok()
            })
            .map_or_default(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .rsplit('\n')
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            });
        if out.is_empty() {
            "its global bin folder".to_owned()
        } else if pm == "bun" {
            out
        } else {
            format!("{out}/bin")
        }
    }

    /// Install the short command (or, under -n, show the command). Returns whether `nomo` is now usable and
    /// ours. Never fails the run, never asks. `no_global`: install nothing, say nothing.
    pub fn install_short_command(&self, no_global: bool) -> bool {
        let state = short_command_state(self);
        if no_global {
            return state.usable();
        }
        let usable = "type nomo pair, nomo status or nomo reset from any folder.";
        match state {
            ShortCommand::Ours => {
                self.say(&self.dim(&format!("The short command is already installed: {usable}")));
                self.say("");
                return true;
            }
            ShortCommand::Foreign => {
                self.say(&self.dim(&format!(
                    "Another program called `nomo` is already on your PATH — keep using `{}`.",
                    self.runner
                )));
                self.say("");
                return false;
            }
            ShortCommand::Old | ShortCommand::Missing => {}
        }
        let cmd = Self::global_install_cmd(false);
        let (pm, rest) = cmd
            .split_first()
            .map_or(("npm", &[][..]), |(p, r)| (p.as_str(), r));
        let fail = self.run(
            pm,
            rest,
            RunOpts {
                quiet: true,
                ..RunOpts::default()
            },
        );
        if self.dry {
            self.say("");
            return false;
        }
        let ok = fail.is_none() && short_command_state(self) != ShortCommand::Missing;
        if fail.is_some() {
            self.say(&format!(
                "Could not install the short nomo command — {} pair works the same.",
                self.runner
            ));
        } else if ok {
            self.say(&format!("Installed the short command: {usable}"));
        } else {
            self.say(&format!(
                "Installed, but {} is not on your PATH — add it, or keep using `{}`.",
                Self::global_bin_dir(pm),
                self.runner
            ));
        }
        self.say("");
        ok
    }
}

/// "Nomo has no engine for this system (<sysname> <machine>), …".
pub fn no_engine_line() -> String {
    #[cfg(unix)]
    let (os, machine) = {
        let u = rustix::system::uname();
        (
            u.sysname().to_string_lossy().into_owned(),
            u.machine().to_string_lossy().into_owned(),
        )
    };
    #[cfg(windows)]
    let (os, machine) = ("Windows_NT".to_owned(), std::env::consts::ARCH.to_owned());
    format!(
        "Nomo has no engine for this system ({os} {machine}), so its hooks stay silent on this computer."
    )
}

/// Is `nomo` on PATH, and is it THIS package? Decided from the file it resolves to (bin/nomo-ai.mjs with a
/// package.json named nomo-ai beside it); a foreign `nomo` is never executed to find out. `node_modules/.bin`
/// entries are skipped (npx/bunx put the package's own bins there while it runs). "Old" is ours at another
/// version than this run's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortCommand {
    Ours,
    Old,
    Foreign,
    Missing,
}

impl ShortCommand {
    pub fn usable(self) -> bool {
        matches!(self, ShortCommand::Ours | ShortCommand::Old)
    }
}

pub fn short_command_state(ctx: &Ctx) -> ShortCommand {
    let path = process_env("PATH").unwrap_or_default();
    // The platform's separator (`;` on Windows, whose `C:\…` entries a `:` split would cut in two).
    for dir in std::env::split_paths(&path) {
        let dir = dir.to_string_lossy();
        if dir.is_empty() || dir.ends_with("/node_modules/.bin") {
            continue;
        }
        let p = format!("{dir}/nomo");
        if !super::executable(Path::new(&p)) {
            continue;
        }
        let Ok(real) = std::fs::canonicalize(&p) else {
            return ShortCommand::Foreign;
        };
        let real = real.to_string_lossy().into_owned();
        let pkg = Path::new(&real)
            .parent()
            .and_then(Path::parent)
            .map(|d| d.join("package.json"))
            .and_then(|f| super::read_text(&f.to_string_lossy()))
            .and_then(|t| crate::base::json::parse_object(&t));
        let Some(pkg) = pkg else {
            return ShortCommand::Foreign;
        };
        if !real.ends_with("/bin/nomo-ai.mjs")
            || pkg.get("name").and_then(|v| v.as_str()) != Some("nomo-ai")
        {
            return ShortCommand::Foreign;
        }
        return if pkg.get("version").and_then(|v| v.as_str()) == Some(ctx.version) {
            ShortCommand::Ours
        } else {
            ShortCommand::Old
        };
    }
    ShortCommand::Missing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically_and_a_release_beats_its_prerelease() {
        assert!(version_newer("2.5.10", "2.5.9"));
        assert!(!version_newer("2.5.9", "2.5.10"));
        assert!(version_newer("2.5.8", "2.5.8-beta.1"));
        assert!(!version_newer("2.5.8", "2.5.8"));
        assert!(version_newer("3", "2.9.9"));
        assert!(!version_newer("x", "0.0.1"));
    }

    #[test]
    fn pair_code_is_the_typeable_code() {
        assert_eq!(
            command_entry("pair", &strings(&["code", "x"])),
            Some(("pair", strings(&["--show-code", "x"])))
        );
        assert_eq!(
            command_entry("status", &[]),
            Some(("status-cmd", Vec::new()))
        );
        assert_eq!(
            command_entry("usage", &strings(&["off"])),
            Some(("usage", strings(&["off"])))
        );
        // Without one of its words the entry would wait for a hook's event.
        for (typed, runs) in [
            (&[][..], Some("status")),
            (&["on"], Some("on")),
            (&["off"], Some("off")),
            (&["status"], Some("status")),
            (&["of"], None),
            (&["on", "x"], None),
        ] {
            let runs = runs.map(|w| ("cc-permission", strings(&[w])));
            assert_eq!(command_entry("approvals", &strings(typed)), runs);
        }
        assert_eq!(command_entry("bogus", &[]), None);
    }

    /// After an install, a copy whose engine cannot run here is named (plan 4.1; test/nomo-ai.test.ts until
    /// 2.5.8): no engine for this system, or one that is not executable. A 2.5.4 copy (no bin/) and an
    /// executable engine say nothing.
    #[cfg(unix)]
    #[test]
    fn an_engine_that_cannot_run_here_is_named() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::base::fsx::testdir::TestDir::new("engine-problem");
        let root = dir.path().to_string_lossy().into_owned();
        let Some(name) = super::super::ctx::engine_name() else {
            return; // a system Nomo builds no engine for: every copy is "no engine"
        };
        assert_eq!(
            Ctx::engine_problem(&root),
            None,
            "no bin/ at all: a 2.5.4 copy"
        );

        let _ = std::fs::create_dir_all(format!("{root}/bin"));
        let _ = std::fs::write(format!("{root}/bin/nomo-other"), "");
        let none = Ctx::engine_problem(&root).unwrap_or_default();
        assert!(
            none.starts_with("Nomo has no engine for this system ("),
            "{none}"
        );
        assert!(
            none.ends_with("), so its hooks stay silent on this computer."),
            "{none}"
        );

        let file = format!("{root}/bin/{name}");
        let _ = std::fs::write(&file, "");
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644));
        assert_eq!(
            Ctx::engine_problem(&root),
            Some(format!(
                "the Nomo engine cannot run: {file}\n  Reinstall, or make it executable: chmod +x '{file}'"
            ))
        );

        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755));
        assert_eq!(Ctx::engine_problem(&root), None);
    }
}
