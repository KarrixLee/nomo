//! The installer flow (`nomo setup [options]`, `bin/nomo-ai.mjs` until 2.5.8): parse, detect, pick, run each
//! agent's leg, the short command, the pair question, "What's left".
//!
//! LOUD ON FAILURE, unlike the plugin's hooks: the user typed it on purpose, so every failure names the step,
//! the command, and what to run by hand. NO POSTINSTALL: it only ever runs because a person (or the Nomo app,
//! or the Windows installer, with `--json`) asked.
//!
//! `--json` (the Nomo app's first launch, the Windows installer): never asks, never pairs, never installs the
//! short command. Every human line goes to stderr; stdout carries one JSON object per agent:
//! `{"agent":"cursor","ok":true,"action":"installed"}`, where action is installed | updated |
//! already-installed (with `update`, the host command to run, when there is one) | skipped (with `reason`) |
//! unsupported (with `error`) | failed (with `error` and `hint`, and `"needs":"git"` when Git is what is
//! missing, NOM-400). `uninstall --json` answers removed |
//! manual (Claude Code, Codex: `update` is the host's own removal command) | failed. The exit status is 1
//! when any agent failed or none was found, 2 for a refused command line. Windows (NOM-331) adds one row for
//! Nomo itself: `{"agent":"nomo","ok":true,"action":"installed"}` (or removed, with `reason` when a test run
//! left the sign-in entry alone | skipped with `reason` "nothing to remove" | failed with `error`;
//! would-install | would-remove under --dry-run), after the agents' rows: Claude Code's and OpenCode's as
//! everywhere, `unsupported` for the rest. There, `uninstall --<agent>` answers removed | failed (OpenCode),
//! manual (Claude Code, Codex) or unsupported (the rest, which removes nothing and fails nothing).
//!
//! macOS (NOM-341) adds the same `nomo` row for Nomo.app, only through `npx nomo-ai` (its bootstrap passes
//! the zip's checksum, `macos_app::HASH_VAR`) and never with `--agents-only`: installed | updated |
//! already-installed | skipped (with `reason`) | failed (with `error`) | would-install. A bare `uninstall` with the
//! app there answers removed | failed | would-remove.
//!
//! `--desktop-only` (Windows, the Inno Setup installer, NOM-341): Nomo itself and no agent, so the only row is
//! Nomo's. `setup --desktop-only --json --sha256 <engine>,<companion>` installs the two files beside the
//! running engine into the install folder, each checked against its hash there, and starts nothing: the installer
//! then copies its own files (the plugin copy Nomo Desktop's first launch reads) and runs the installed engine's
//! `setup --desktop-only --start-only --json`, which starts Nomo Desktop (it owns the Run value and the first
//! launch) and installs nothing (`{"agent":"nomo","ok":true,"action":"started"}`). `uninstall --desktop-only
//! --json` stops Nomo Desktop and the helper, removes the Run value and Nomo's files, and leaves the agents and
//! the pairing alone.

use serde::Serialize;

use super::agents::{ALL, AgentId, Done, Failure, claude_plugin_command};
use super::commands::short_command_state;
use super::ctx::{AppCopy, Ctx, OnOff, REPO, Sigint};
use super::out::Out;
use super::picker::{Choice, ask, interactive};
use super::windows::Removal;
use crate::base::paths::process_env;

/// What the command line asked for.
#[derive(Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one field per command-line switch, read once"
)]
struct Args {
    picked: Vec<AgentId>,
    /// The agents spelled out by flag, as opposed to swept in by --all.
    named: Vec<AgentId>,
    all: bool,
    yes: bool,
    uninstall: bool,
    no_global: bool,
    /// `--desktop-only`: Nomo itself, no agent (the Windows installer).
    desktop_only: bool,
    /// `--start-only` (with `--desktop-only`): start the Nomo Desktop beside this engine, install nothing.
    start_only: bool,
    /// `--agents-only` (Nomo Desktop's own runs, NOM-341): the agents, and Nomo itself left alone, so the tray
    /// never reinstalls or restarts itself (Windows: the install folder; macOS: Nomo.app). Also the way
    /// to skip the app on a Mac.
    agents_only: bool,
}

#[derive(Debug)]
enum Parsed {
    Run(Args),
    Help,
    Version,
    NeedsValue(&'static str, &'static str),
    BadApprovals,
    Bad(String),
}

/// One agent's machine-readable result (`--json`).
#[derive(Serialize)]
struct Report<'a> {
    agent: &'a str,
    ok: bool,
    action: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    update: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'a str>,
    /// What a failed leg needs first: only `"git"` (NOM-400), which Nomo Desktop's menu offers to get.
    #[serde(skip_serializing_if = "Option::is_none")]
    needs: Option<&'a str>,
}

impl Ctx {
    fn result(&self, r: &Report<'_>) {
        if let Ok(line) = crate::base::json::to_js_json(r) {
            self.out.result(&line);
        }
    }

    /// One help row: the command, padded so the descriptions line up whichever name is shown.
    fn row(&self, c: &str, what: &str) -> String {
        let width = self.cmd.len() + 12;
        format!("  {:<width$} {what}", format!("{}{c}", self.cmd))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the help text, top to bottom as it prints"
    )]
    pub fn usage(&self) -> String {
        let cmd = &self.cmd;
        let width = cmd.len() + 12;
        let mut u = vec![
            format!(
                "{} {} — install (or update) the Nomo plugin for your coding agents.",
                self.invoked, self.version
            ),
            String::new(),
            self.row(
                "",
                "detect agents (ticked), press Enter, install, then pair",
            ),
        ];
        if cmd == "bunx nomo-ai" {
            u.push(format!("  {:<width$} same, without bun", "npx nomo-ai"));
        }
        u.push(String::new());
        u.push(
            "Commands (from any folder; they run your installed Nomo, shared by every agent here):"
                .to_owned(),
        );
        u.push(self.row(
            " pair",
            "pair this computer with your phone (opens the QR page, then waits",
        ));
        u.push(
            self.row(
                "",
                "for the scan); `pair code` prints the typeable code instead",
            )
            .replacen(cmd.as_str(), &" ".repeat(cmd.len()), 1),
        );
        u.push(self.row(
            " status",
            "is this computer paired, and is each agent set up",
        ));
        u.push(self.row(
            " reset",
            "clear stuck sessions and send your activity summary now",
        ));
        u.push(self.row(
            " unpair",
            "disconnect this computer from your phone (every agent here)",
        ));
        u.push(self.row(
            " usage",
            "stop or resume sending your usage limits (`usage off`, `usage on`)",
        ));
        u.push(self.row(
            " approvals",
            "pause or resume answering from your phone (`approvals off`, `approvals on`)",
        ));
        if cfg!(windows) {
            u.push(self.row(
                " update",
                "update the Nomo app now (`update --check` only checks)",
            ));
        }
        u.push(self.row(
            " uninstall",
            "remove Nomo from the agents you name (see below)",
        ));
        u.push(String::new());
        u.extend(
            [
                "An agent that already has Nomo shows an update instead of an install. OpenCode's is",
                "done for you — it has no marketplace, so its checkout is its version. Claude Code and",
                "Codex own their own updates, so their command is printed for you to run.",
                "",
                "Agents (naming any one of these skips the picker):",
                "  --claude                Claude Code",
                "  --codex                 OpenAI Codex",
                "  --opencode              OpenCode",
                "  --cursor                Cursor (desktop app + cursor-agent CLI)",
                "  --antigravity           Google Antigravity (desktop app + agy CLI)",
                "  --devin                 Devin (CLI + Devin Desktop's Devin Local)",
                "  --muse                  Muse Code (Meta's muse CLI)",
                "  --all                   all of them (Cursor/Antigravity/Devin/Muse only if on this machine)",
                "",
                "Options:",
                "  -y, --yes               no prompts; install every agent detected on this machine",
            ]
            .map(str::to_owned),
        );
        u.push(format!(
            "                          (never pairs — run `{cmd} pair` after)"
        ));
        u.extend(
            [
                "      --uninstall         same as the `uninstall` command",
                "  -n, --dry-run           print the commands that would run, run nothing",
                "      --no-global         do not install the short `nomo` command (installed by default",
                "                          once an agent is set up, so `nomo pair` works from any folder)",
                "      --ref <branch|tag>  OpenCode, Cursor, Antigravity, Devin and Muse only: install from this ref of the",
                "                          repo instead of its default branch. Claude Code and Codex",
                "                          install through their own marketplaces, which read the",
                "                          default branch and take no ref — --ref cannot pin them.",
                "      --approvals on|off  Cursor only: send Cursor's shell commands to your phone",
            ]
            .map(str::to_owned),
        );
        u.push(format!(
            "                          (needs Cursor's Run Everything mode), e.g. {cmd} --cursor --approvals on"
        ));
        u.extend(
            [
                "      --from <folder>     fill ~/.nomo from this plugin folder (the Nomo app's own copy)",
                "                          instead of git; replaces a git checkout of Nomo once",
                "      --from-engine       the same from the plugin built into this engine (Windows)",
                "      --json              for the Nomo app and installers: no prompts, never pairs; one",
                "                          JSON result per agent on stdout (needs agents or --yes)",
                "      --agents-only       the agents only, not the Nomo app itself (the Nomo app's own runs)",
                "  -h, --help              this",
                "  -v, --version           print the version",
                "",
                "In a terminal, the install ends with one question: \"Pair your phone now? [Y/n]\" (Enter",
                "is yes; skipped when this computer is already paired). It never pairs without that",
                "answer — --yes, --dry-run, CI and piped runs never ask and never pair. Pair any time",
            ]
            .map(str::to_owned),
        );
        u.push(format!(
            "with `{cmd} pair`, or from inside the agent (/nomo-cc:pair, $nomo-pair, /nomo-pair)."
        ));
        if cmd != "nomo" {
            u.push(String::new());
            u.push("Short form: the installer also adds the `nomo` command, so `nomo pair`, `nomo status`, …".to_owned());
            u.push(
                "work too. Never `bunx nomo` / `npx nomo`: that package is not ours.".to_owned(),
            );
        }
        u.push(String::new());
        u.push("Uninstall (removes only what Nomo wrote; your phone stays paired for your other agents):".to_owned());
        u.push(format!(
            "  {cmd} uninstall --cursor        Nomo's entries in ~/.cursor/hooks.json + /nomo-* skills"
        ));
        u.push(format!(
            "  {cmd} uninstall --antigravity   the \"nomo\" block in ~/.gemini/config/hooks.json + plugin"
        ));
        u.push(format!(
            "  {cmd} uninstall --devin         Nomo's hooks in ~/.config/devin/config.json + /nomo-* skills"
        ));
        u.push(format!(
            "  {cmd} uninstall --muse          Nomo's hooks in ~/.config/muse/settings.json"
        ));
        u.push("  (the same as: nomo setup <agent>-install --uninstall)".to_owned());
        u.push(format!(
            "  {cmd} uninstall --opencode      the plugin stub ~/.config/opencode/plugins/nomo.js + /nomo-* commands"
        ));
        u.extend(
            [
                "Not covered — each host removes its own install:",
                "  Claude Code   claude plugin uninstall nomo-cc@nomo",
                "  Codex         codex plugin remove nomo@nomo",
                "  Devin plugin  devin plugins remove nomo",
            ]
            .map(str::to_owned),
        );
        u.join("\n")
    }

    fn parse_args(&mut self, argv: &[String]) -> Parsed {
        let mut a = Args::default();
        let mut it = argv.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "-h" | "--help" => return Parsed::Help,
                "-v" | "--version" => return Parsed::Version,
                "-y" | "--yes" => a.yes = true,
                "-n" | "--dry-run" => self.dry = true,
                "--uninstall" => a.uninstall = true,
                // --global: the opt-in when the short command was asked about; the default now, still
                // accepted. --json: read before parsing (it picks where the output goes).
                "--global" | "--json" => {}
                "--no-global" => a.no_global = true,
                "--desktop-only" => a.desktop_only = true,
                "--start-only" => a.start_only = true,
                "--agents-only" => a.agents_only = true,
                "--from-engine" => self.from = Some(AppCopy::Engine),
                "--all" => {
                    a.all = true;
                    for ag in ALL {
                        if !a.picked.contains(&ag) {
                            a.picked.push(ag);
                        }
                    }
                }
                other => {
                    if let Some((flag, inline)) = value_flag(other, "--ref") {
                        // A missing value would otherwise swallow the next flag and pin to "--opencode".
                        let v = inline.or_else(|| it.next().cloned());
                        match v {
                            Some(v) if !v.is_empty() && !v.starts_with('-') => {
                                self.git_ref = Some(v);
                            }
                            _ => return Parsed::NeedsValue(flag, "a branch or tag name"),
                        }
                    } else if let Some((flag, inline)) = value_flag(other, "--from") {
                        let v = inline.or_else(|| it.next().cloned());
                        match v {
                            Some(v) if !v.is_empty() && !v.starts_with('-') => {
                                self.from = Some(AppCopy::Dir(v));
                            }
                            _ => return Parsed::NeedsValue(flag, "the plugin folder to copy"),
                        }
                    } else if let Some((flag, inline)) = value_flag(other, "--sha256") {
                        let v = inline.or_else(|| it.next().cloned());
                        match v {
                            Some(v) if !v.is_empty() && !v.starts_with('-') => {
                                self.hashes = Some(v);
                            }
                            _ => {
                                return Parsed::NeedsValue(
                                    flag,
                                    "<engine sha256>,<Nomo app sha256>",
                                );
                            }
                        }
                    } else if let Some((_, inline)) = value_flag(other, "--approvals") {
                        let v = inline.or_else(|| it.next().cloned());
                        self.approvals = match v.as_deref() {
                            Some("on") => Some(OnOff::On),
                            Some("off") => Some(OnOff::Off),
                            _ => return Parsed::BadApprovals,
                        };
                    } else if let Some(ag) = other.strip_prefix("--").and_then(AgentId::from_id) {
                        if !a.picked.contains(&ag) {
                            a.picked.push(ag);
                        }
                        if !a.named.contains(&ag) {
                            a.named.push(ag);
                        }
                    } else {
                        return Parsed::Bad(other.to_owned());
                    }
                }
            }
        }
        Parsed::Run(a)
    }

    /// --ref reaches only the checkout agents. Saying so out loud is the point.
    fn ref_caveat(&self, selected: &[AgentId]) {
        let r = self.git_ref.as_deref().unwrap_or_default();
        let ignoring: Vec<&str> = ALL
            .into_iter()
            .filter(|a| !a.from_checkout() && selected.contains(a))
            .map(AgentId::label)
            .collect();
        self.say(&format!(
            "{} --ref {r} pins the {} checkout (OpenCode, Cursor, Antigravity, Devin, Muse Code) only.",
            self.bold("Note:"),
            self.checkout
        ));
        if !ignoring.is_empty() {
            self.say(&self.dim(&format!(
                "  {} install through their own marketplace, which takes an",
                ignoring.join(" and ")
            )));
            self.say(&self.dim(&format!(
                "  owner/repo and reads {REPO}'s default branch. There is no ref to pass it, so"
            )));
            self.say(&self.dim(&format!(
                "  {} will install from the default branch regardless.",
                if ignoring.len() > 1 {
                    "those legs"
                } else {
                    "that leg"
                }
            )));
        }
        if !ALL
            .into_iter()
            .any(|a| a.from_checkout() && selected.contains(&a))
        {
            self.say(
                &self.dim("  None of them is selected, so --ref changes nothing in this run."),
            );
        }
        self.say("");
    }

    /// OpenCode's install is files `nomo setup opencode-install` generated: nothing to hand back to a host CLI
    /// and no checkout needed. Removes ONLY files carrying the installer's ownership proof (the stub must
    /// re-export a Nomo `dist/opencode.js` or carry the marker; a command file must carry the marker).
    /// Nomo's stub and its `/nomo-*` command files in OpenCode's config folder (each checked for Nomo's
    /// mark), and that folder.
    fn opencode_targets(&self) -> (std::path::PathBuf, Vec<std::path::PathBuf>) {
        // Joined, never formatted with `/`: the printed paths are the platform's own (Windows: `\`).
        let dir = self.config_home().join("opencode");
        let mine = |path: &std::path::Path, proofs: &[&str]| {
            std::fs::read(path).is_ok_and(|b| {
                let t = String::from_utf8_lossy(&b);
                proofs.iter().any(|p| t.contains(p))
            })
        };
        let mut targets = Vec::new();
        // plugins/ is today's stub; plugin/ the one the installer migrates away.
        for sub in ["plugins", "plugin"] {
            let stub = dir.join(sub).join("nomo.js");
            if mine(&stub, &["nomo-opencode-install", "dist/opencode.js"]) {
                targets.push(stub);
            }
        }
        let commands = dir.join("commands");
        for name in super::dir_names(&commands.to_string_lossy()) {
            let md = std::path::Path::new(&name)
                .extension()
                .is_some_and(|e| e == "md");
            if !(name.starts_with("nomo-") && md) {
                continue;
            }
            let file = commands.join(&name);
            if mine(&file, &["nomo-opencode-install"]) {
                targets.push(file);
            }
        }
        (dir, targets)
    }

    /// Anything of Nomo's in OpenCode's config folder ([`Self::opencode_targets`]).
    fn has_opencode_stub(&self) -> bool {
        !self.opencode_targets().1.is_empty()
    }

    fn uninstall_opencode(&self) -> Option<String> {
        let (dir, targets) = self.opencode_targets();
        if targets.is_empty() {
            self.say(&format!(
                "  {}",
                self.dim(&format!("nothing of Nomo's in {}", dir.display()))
            ));
            return None;
        }
        for file in &targets {
            let shown = file.display();
            if self.dry {
                self.say(&format!("  {} {shown}", self.dim("would remove:")));
                continue;
            }
            if let Err(e) = std::fs::remove_file(file) {
                return Some(format!("could not remove {shown}: {e}"));
            }
            self.say(&format!("  {} {shown}", self.dim("removed")));
        }
        if !self.dry {
            // Only if empty: a folder holding the user's own plugins stays (an error here is that case, or none).
            let _ = std::fs::remove_dir(dir.join("plugin"));
        }
        self.say(&format!(
            "  Restart OpenCode to unload it. {}",
            self.dim("OpenCode 2.x background service: opencode service restart")
        ));
        None
    }

    /// Claude Code's and Codex's plugins are removed by the host's own command: printed, never run.
    fn manual_uninstall_row(&self, agent: AgentId, manual: &str) {
        self.say(&format!(
            "  {}",
            self.dim("not covered by nomo-ai — remove it with:")
        ));
        self.say(&format!("    {}", self.bold(manual)));
        self.result(&Report {
            agent: agent.id(),
            ok: true,
            action: "manual",
            update: Some(manual),
            reason: None,
            error: None,
            hint: None,
            needs: None,
        });
        self.say("");
    }

    /// An agent flag is REQUIRED: removing is the one action a stray Enter must never do. On macOS a bare
    /// `uninstall` takes out Nomo.app when it is there ([`uninstall_mac_app`]), and only that.
    fn uninstall(&self, selected: &[AgentId]) -> i32 {
        if selected.is_empty()
            && cfg!(target_os = "macos")
            && let Some(code) = uninstall_mac_app(self)
        {
            return code;
        }
        if selected.is_empty() {
            self.err("nomo-ai: --uninstall needs to know which agent — name it, e.g.:");
            self.err(&format!(
                "  {} uninstall --devin   (or --muse, --cursor, --antigravity, --opencode)",
                self.cmd
            ));
            return 2;
        }
        if self.dry {
            self.say(&self.dim("dry run — nothing will be removed\n"));
        }
        let mut failed = false;
        for agent in ALL.into_iter().filter(|a| selected.contains(a)) {
            failed |= self.uninstall_one(agent);
        }
        // Not removed here: every agent's terminal commands use it.
        if short_command_state(self).usable() {
            self.say(&self.dim(&format!(
                "The short `nomo` command stays. To remove it too: {}",
                Self::global_install_cmd(true).join(" ")
            )));
        }
        i32::from(failed)
    }

    /// One agent's uninstall under its heading, with its `--json` row. True when it failed.
    fn uninstall_one(&self, agent: AgentId) -> bool {
        self.say(&self.bold(agent.label()));
        let fail = if agent == AgentId::OpenCode {
            self.uninstall_opencode()
        } else if let Some(manual) = agent.manual_uninstall() {
            if agent == AgentId::Claude {
                let installed = self.installed(AgentId::Claude);
                self.manual_uninstall_row(agent, &claude_plugin_command("uninstall", &installed));
            } else {
                self.manual_uninstall_row(agent, manual);
            }
            return false;
        } else {
            self.uninstall_leg(agent)
        };
        if let Some(f) = &fail {
            self.err(&format!("  {}: {f}", self.bold("FAILED")));
        }
        self.result(&Report {
            agent: agent.id(),
            ok: fail.is_none(),
            action: if fail.is_none() { "removed" } else { "failed" },
            update: None,
            reason: None,
            error: fail.as_deref(),
            hint: None,
            needs: None,
        });
        self.say("");
        fail.is_some()
    }

    /// Ask once whether to turn on Cursor phone approvals (NOM-289), only on a FIRST Cursor install with a
    /// person at a terminal; a yes runs the leg with `--approvals on`.
    fn offer_approvals(&mut self, yes: bool) {
        if self.approvals.is_some()
            || yes
            || self.dry
            || self.out.json()
            || in_ci()
            || !interactive()
            || self.status(AgentId::Cursor).installed.yes()
        {
            return;
        }
        self.say(&self.bold("Send Cursor's shell commands to your phone for Allow / Deny?"));
        self.say("It needs Cursor's \"Run Everything\" mode. Details: https://docs.nomo.gg/sessions/cursor#phone-approvals");
        let answer = ask(self, &format!("{} [y/N] ", self.bold("Turn on?")));
        if answer.is_some_and(|a| matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes")) {
            self.approvals = Some(OnOff::On);
        } else {
            self.say(&format!(
                "Phone approvals stay off. To turn them on later: {} --cursor --approvals on",
                self.cmd
            ));
        }
        self.say("");
    }

    /// `Pair your phone now? [Y/n]`, or nothing. Never under --yes, --dry-run, --json, CI, without a terminal on
    /// both ends, nor when no installed copy can run the pair entry. Enter is yes; Ctrl-D is no.
    fn offer_pair(&self, yes: bool) -> bool {
        if yes
            || self.dry
            || self.out.json()
            || in_ci()
            || !interactive()
            || self.installed_entry("pair").is_none()
        {
            return false;
        }
        let answer = ask(
            self,
            &format!("{} [Y/n] ", self.bold("Pair your phone now?")),
        );
        self.say("");
        answer.is_some_and(|a| matches!(a.trim().to_ascii_lowercase().as_str(), "" | "y" | "yes"))
    }

    /// Exactly what `nomo pair` runs. Ctrl-C while it waits stops the pairing, not the installer.
    fn run_pair(&self) {
        let hold = self.sigint.hold();
        self.run_command("pair", &[]);
        drop(hold);
        self.say("");
    }

    /// One numbered list of what is left. The pair step leads it when this computer is still unpaired (OpenCode
    /// reads the pairing once at server start, so pairing comes before the restarts).
    fn summary(&self, done: &[AgentId], cli: &str, was_paired: bool) {
        let mut steps: Vec<String> = done.iter().flat_map(|a| self.next(*a)).collect();
        if !self.is_paired() {
            let how = if self.installed_entry("pair").is_some() {
                format!("run `{cli} pair` from any folder")
            } else {
                format!("type {}", done.first().map_or("", |a| self.pair_hint(*a)))
            };
            steps.insert(0, format!("Pair your phone: {how}, then scan the QR code with the Nomo app. One pairing covers every agent."));
        } else if was_paired {
            self.say(&self.dim("This computer is already paired with your phone."));
        }
        if steps.is_empty() {
            self.say(&self.bold("All set — nothing left to do."));
        } else {
            self.say(&self.bold("What's left:"));
            for (i, s) in steps.iter().enumerate() {
                self.say(&format!("  {}. {s}", i + 1));
            }
        }
        self.say("");
        self.say(&self.dim("Docs: https://docs.nomo.gg"));
    }

    /// The CVE-2026-111497 runtime floor for what is still JavaScript (the bootstrap, the short command): a
    /// WARNING only, the install goes ahead.
    fn runtime_floor(&self) {
        // The bootstrap's own runtime, and a bun on PATH as well (what `bunx nomo-ai` and OpenCode would run
        // on); with neither known, node. `node --version` says v22.…; the bootstrap and the JS installer did not.
        let from_bootstrap = process_env("NOMO_AI_RUNTIME").and_then(|r| {
            r.split_once(' ')
                .map(|(name, version)| (name.to_owned(), version.to_owned()))
        });
        let mut found: Vec<(String, String)> = from_bootstrap.into_iter().collect();
        if !found.iter().any(|(name, _)| name == "bun")
            && Ctx::has_program("bun")
            && let Some(v) = probe_version("bun")
        {
            found.push(("bun".to_owned(), v));
        }
        if found.is_empty()
            && let Some(v) = probe_version("node")
        {
            found.push(("node".to_owned(), v.trim_start_matches('v').to_owned()));
        }
        for (name, version) in found {
            if let Some((what, fix)) = runtime_floor_warning(&name, &version) {
                self.say(&format!("{} {what}.", self.bold("Warning:")));
                self.say(&format!("  Nomo still installs and runs; {fix}"));
                self.say("");
            }
        }
    }
}

impl Ctx {
    /// One agent's leg, its "ok" / "FAILED" line and its `--json` result.
    fn run_one(&self, agent: AgentId) -> std::result::Result<(), Failure> {
        self.say(&self.bold(agent.label()));
        match self.install(agent) {
            Ok(d) => {
                self.say(&format!(
                    "  {}",
                    if self.dry { "ok (dry run)" } else { "ok" }
                ));
                let (action, update) = match &d {
                    Done::Installed => ("installed", None),
                    Done::Updated => ("updated", None),
                    Done::AlreadyInstalled { update } => ("already-installed", update.as_deref()),
                };
                self.result(&Report {
                    agent: agent.id(),
                    ok: true,
                    action,
                    update,
                    reason: None,
                    error: None,
                    hint: None,
                    needs: None,
                });
            }
            Err(f) => {
                self.say(&format!("  {}", self.bold("FAILED")));
                self.result(&Report {
                    agent: agent.id(),
                    ok: false,
                    action: "failed",
                    update: None,
                    reason: None,
                    error: Some(&f.error),
                    hint: Some(&f.hint),
                    needs: f.needs_git.then_some("git"),
                });
                return Err(f);
            }
        }
        Ok(())
    }
}

/// `--flag value` or `--flag=value`: the flag's name and the inline value, if any.
fn value_flag(arg: &str, flag: &'static str) -> Option<(&'static str, Option<String>)> {
    if arg == flag {
        return Some((flag, None));
    }
    arg.strip_prefix(flag)?
        .strip_prefix('=')
        .map(|v| (flag, Some(v.to_owned())))
}

/// `CI` set to anything but empty/0/false.
fn in_ci() -> bool {
    process_env("CI").is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
}

/// How long [`probe_version`] waits for an answer.
const VERSION_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// `<program> --version`, trimmed, when [`find_program`](crate::base::program::find_program) finds it (or
/// `program` is a path) and answers within [`VERSION_WAIT`]: one that hangs is killed and reads as "no
/// version", never a setup that waits forever.
pub(super) fn probe_version(program: &str) -> Option<String> {
    let path = if program.contains(['/', '\\']) {
        std::path::PathBuf::from(program)
    } else {
        crate::base::program::find_program(program, &process_env).ok()?
    };
    let mut child = std::process::Command::new(path)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = std::io::Read::read_to_end(&mut stdout, &mut out);
            let _ = tx.send(out);
        });
    }
    let answer = rx.recv_timeout(VERSION_WAIT);
    // Whatever the answer, the wait below must not block: a child that hangs, or one that closed its stdout but
    // keeps running, is killed (a version it printed still counts). One that already exited is left alone; a
    // kill that loses the race to its exit fails harmlessly.
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.kill();
    }
    let _ = child.wait();
    let v = String::from_utf8_lossy(&answer.ok()?).trim().to_owned();
    (!v.is_empty()).then_some(v)
}

/// CVE-2026-111497 (brotli decompression): any bun below 1.4.4, and node 22.x below 22.23.4. A twin of
/// `runtime_floor_warning` in commands/status.rs, which words it for status.
pub fn runtime_floor_warning(name: &str, version: &str) -> Option<(String, &'static str)> {
    let v: Vec<u64> = version
        .trim_start_matches('v')
        .split(['.', '+', '-'])
        .take(3)
        .map(|n| n.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let [a, b, c] = v.as_slice() else {
        return None;
    };
    let below = |f: [u64; 3]| (*a, *b, *c) < (f[0], f[1], f[2]);
    let what = format!("{name} {version} is affected by CVE-2026-111497 (brotli decompression)");
    match name {
        "bun" if below([1, 4, 4]) => Some((what, "upgrade to bun 1.4.4 or newer: bun upgrade")),
        "node" if *a == 22 && below([22, 23, 4]) => {
            Some((what, "upgrade Node.js to 22.23.4 or newer"))
        }
        _ => None,
    }
}

/// `nomo setup [options]` (and its commands).
pub fn main(argv: &[String]) -> i32 {
    let json = argv.iter().any(|a| a == "--json");
    let mut ctx = Ctx::new(Out::new(json));
    ctx.sigint = Sigint::install();
    run(&mut ctx, argv)
}

fn run(ctx: &mut Ctx, words: &[String]) -> i32 {
    let mut line = words.to_vec();
    // A first word that is not a flag is a command. An unknown one fails here, never an install.
    if let Some(first) = line.first().filter(|a| !a.starts_with('-')).cloned() {
        let rest: Vec<String> = line.iter().skip(1).cloned().collect();
        if first == "uninstall" {
            line = std::iter::once("--uninstall".to_owned())
                .chain(rest)
                .collect();
        } else if first == "approvals" || super::commands::command_entry(&first, &rest).is_some() {
            return ctx.run_command(&first, &rest);
        } else {
            ctx.err(&format!("nomo-ai: unknown command: {first}\n"));
            ctx.err(&ctx.usage());
            return 2;
        }
    }
    let mut args = match ctx.parse_args(&line) {
        Parsed::Run(a) => a,
        Parsed::Help => {
            ctx.say(&ctx.usage());
            return 0;
        }
        Parsed::Version => {
            ctx.say(ctx.version);
            return 0;
        }
        Parsed::NeedsValue(flag, what) => {
            ctx.err(&format!("nomo-ai: {flag} needs {what}\n"));
            ctx.err(&ctx.usage());
            return 2;
        }
        Parsed::Bad(arg) => {
            ctx.err(&format!("nomo-ai: unknown argument: {arg}\n"));
            ctx.err(&ctx.usage());
            return 2;
        }
        Parsed::BadApprovals => {
            ctx.err(&format!(
                "nomo-ai: --approvals takes on or off, e.g. {} --cursor --approvals on",
                ctx.cmd
            ));
            return 2;
        }
    };
    if args.agents_only && args.uninstall {
        ctx.err("nomo-ai: --agents-only is for setting agents up, not for uninstall. To take Nomo out of an agent: uninstall --<agent>");
        return 2;
    }
    // The two halves of a Windows install never meet: the installer's run is Nomo itself, Nomo Desktop's the agents.
    if args.agents_only && (args.desktop_only || args.start_only || ctx.hashes.is_some()) {
        ctx.err("nomo-ai: --agents-only cannot be combined with --desktop-only, --start-only or --sha256: one sets up the agents, the others Nomo itself.");
        return 2;
    }
    let picked = std::mem::take(&mut args.picked);

    // --approvals is the Cursor leg's switch, so only an install of Cursor alone takes it.
    if let Some(a) = ctx.approvals {
        if args.uninstall {
            ctx.err(&format!("nomo-ai: --approvals cannot be combined with uninstall. `uninstall --cursor` already removes the approvals entry; to keep Nomo and only turn approvals off: {} --cursor --approvals off", ctx.cmd));
            return 2;
        }
        if picked != [AgentId::Cursor] {
            ctx.err(&format!(
                "nomo-ai: --approvals is for Cursor only. Use it with --cursor and no other agent: {} --cursor --approvals {}",
                ctx.cmd,
                a.word()
            ));
            return 2;
        }
    }
    let explicit = !picked.is_empty();
    if (args.desktop_only || ctx.hashes.is_some()) && !cfg!(windows) {
        ctx.err("nomo-ai: --desktop-only and --sha256 are for the Windows installer.");
        return 2;
    }
    // The installer's own hashes, never a second way past the npx bootstrap's check.
    if ctx.hashes.is_some() && !args.desktop_only {
        ctx.err("nomo-ai: --sha256 is for the Windows installer and needs --desktop-only.");
        return 2;
    }
    if args.start_only && (!args.desktop_only || args.uninstall || ctx.hashes.is_some()) {
        ctx.err("nomo-ai: --start-only is for the Windows installer: --desktop-only --start-only, nothing else.");
        return 2;
    }
    if args.desktop_only && explicit {
        ctx.err(
            "nomo-ai: --desktop-only sets up Nomo itself and no agent; leave out the agent flags.",
        );
        return 2;
    }
    if ctx.out.json() && !explicit && !args.yes && !args.uninstall && !args.desktop_only {
        ctx.err("nomo-ai: --json never asks, so name the agents (--claude, --opencode, … or --all) or pass --yes.");
        return 2;
    }

    for line in super::style::banner(ctx.style, ctx.version) {
        ctx.say(&line);
    }

    if cfg!(windows) {
        return windows_flow(ctx, &args, &picked);
    }
    if args.uninstall {
        return ctx.uninstall(&picked);
    }

    install(ctx, &args, picked, explicit)
}

/// A bare `uninstall` on macOS when Nomo.app is installed (NOM-341): the app out, as on Windows Nomo
/// itself, and the agents left alone (they need their flags, as before). `None`: no app, so a bare `uninstall`
/// is the usage error it always was.
fn uninstall_mac_app(ctx: &Ctx) -> Option<i32> {
    let outcome = ctx.remove_mac_app()?;
    ctx.say(&ctx.bold("Nomo app"));
    match &outcome {
        Ok((lines, _)) => {
            for line in lines {
                ctx.say(&format!("  {line}"));
            }
            ctx.say(&format!(
                "  {}",
                if ctx.dry { "ok (dry run)" } else { "ok" }
            ));
        }
        Err(e) => {
            ctx.say(&format!("  {}", ctx.bold("FAILED")));
            ctx.err(&format!("nomo-ai: Nomo app — FAILED\n  {e}"));
        }
    }
    ctx.result(&Report {
        agent: "nomo",
        ok: outcome.is_ok(),
        action: match &outcome {
            Ok((_, false)) => "skipped",
            Ok(_) if ctx.dry => "would-remove",
            Ok(_) => "removed",
            Err(_) => "failed",
        },
        update: None,
        reason: matches!(outcome, Ok((_, false))).then_some("no copy of the Nomo app to remove"),
        error: outcome.as_ref().err().map(String::as_str),
        hint: None,
        needs: None,
    });
    ctx.say("");
    ctx.say(&ctx.dim(&format!(
        "Your agents keep Nomo. To take it out of one too: {} uninstall --<agent> (see --help)",
        ctx.cmd
    )));
    Some(i32::from(outcome.is_err()))
}

/// Nomo.app on macOS, after the agents (as `windows_flow` puts Nomo itself after them), under its heading
/// with its `--json` row. Only through `npx nomo-ai`, whose bootstrap passes the release's checksum
/// (`macos_app::HASH_VAR`); never for `--agents-only`. True when it failed.
fn mac_app_step(ctx: &Ctx) -> bool {
    use super::macos_app::{Checksum, HASH_VAR, checksum};
    let want = checksum(process_env(HASH_VAR).as_deref());
    if want == Checksum::NotAsked {
        return false;
    }
    ctx.say(&ctx.bold("Nomo app"));
    let outcome = ctx.install_mac_app(&want);
    let (action, reason) = match &outcome {
        Ok(done) => (
            done.action(),
            match done {
                super::macos_app::Done::Skipped(why) => Some(*why),
                _ => None,
            },
        ),
        Err(_) => ("failed", None),
    };
    ctx.result(&Report {
        agent: "nomo",
        ok: outcome.is_ok(),
        action,
        update: None,
        reason,
        error: outcome.as_ref().err().map(String::as_str),
        hint: None,
        needs: None,
    });
    match &outcome {
        Ok(_) => ctx.say(&format!(
            "  {}",
            if ctx.dry { "ok (dry run)" } else { "ok" }
        )),
        Err(e) => {
            ctx.say(&format!("  {}", ctx.bold("FAILED")));
            ctx.err(&format!(
                "nomo-ai: Nomo app — FAILED\n  {e}\n  Your agents are set up; run `{}` again to retry, or download the Nomo \
                 app from {}",
                ctx.runner,
                crate::desktop::mac_bundle::DOWNLOAD_PAGE
            ));
        }
    }
    ctx.say("");
    outcome.is_err()
}

/// Windows (NOM-331, NOM-333, NOM-334): Claude Code and OpenCode get their legs, as on macOS and Linux (the
/// host's own `claude plugin` commands; the `~/.nomo` checkout and its `opencode-install`); every other agent one
/// plain line (`windows::agent_line`). The named agents, else those detected, in the usual order; then Nomo
/// itself: into the install folder with Nomo Desktop started, then the pair question and "What's left". An
/// Administrator terminal is refused before anything is written. A bare `uninstall` removes OpenCode's stub and
/// prints Claude Code's own removal command when they are there (`uninstall_agents_windows`), then takes Nomo
/// out of the install folder; `uninstall --<agent>` removes OpenCode's stub, prints the host's own removal
/// command for Claude Code and Codex, says "not on Windows yet" for the rest, and never removes Nomo itself.
/// No picker and no short command (its PATH check is Unix-only; `npx nomo-ai pair` works the same).
fn windows_flow(ctx: &mut Ctx, args: &Args, picked: &[AgentId]) -> i32 {
    if args.desktop_only {
        return desktop_only(ctx, args);
    }
    if args.uninstall && !picked.is_empty() {
        if ctx.dry {
            ctx.say(&ctx.dim("dry run — nothing will be removed\n"));
        }
        let mut failed = false;
        for agent in ALL.into_iter().filter(|a| picked.contains(a)) {
            if agent.on_windows() || agent.manual_uninstall().is_some() {
                failed |= ctx.uninstall_one(agent);
            } else {
                ctx.say(&ctx.bold(agent.label()));
                unsupported_row(ctx, agent, "  ");
                ctx.say("");
            }
        }
        return i32::from(failed);
    }
    if !args.uninstall {
        ctx.runtime_floor();
        if said_elevated_refusal(ctx, false) {
            return 1;
        }
        // Before Nomo Desktop is started below (nomo_step): see install's.
        if !ctx.dry {
            ctx.mark_agents_set_up();
        }
    }
    let agents: Vec<AgentId> = if args.uninstall {
        Vec::new()
    } else if picked.is_empty() {
        ALL.into_iter().filter(|a| ctx.detect(*a)).collect()
    } else {
        // The usual order, not the command line's (as `install` does).
        ALL.into_iter().filter(|a| picked.contains(a)).collect()
    };
    let legs: Vec<AgentId> = agents.iter().copied().filter(|a| a.on_windows()).collect();
    // No picker on Windows: OpenCode's updater (a `git fetch`) is asked only when its leg runs.
    ctx.preflight(&legs, true);
    if ctx.git_ref.is_some() && !legs.is_empty() {
        ctx.ref_caveat(&legs);
    }
    if ctx.dry {
        ctx.say(&ctx.dim(if args.uninstall {
            "dry run — nothing will be removed\n"
        } else {
            "dry run — nothing will be written\n"
        }));
    }
    let mut done = Vec::new();
    let mut failures: Vec<(AgentId, Failure)> = Vec::new();
    for agent in agents {
        if agent.on_windows() {
            match ctx.run_one(agent) {
                Ok(()) => done.push(agent),
                Err(f) => failures.push((agent, f)),
            }
        } else {
            unsupported_row(
                ctx,
                agent,
                &format!("{} ", ctx.bold(&format!("{}:", agent.label()))),
            );
        }
        ctx.say("");
    }
    let mut removal_failed = false;
    if args.uninstall {
        removal_failed = uninstall_agents_windows(ctx);
    }
    if args.agents_only {
        report_failures(ctx, &failures);
        return i32::from(!failures.is_empty());
    }
    let outcome = nomo_step(
        ctx,
        if args.uninstall {
            NomoStep::Remove
        } else {
            NomoStep::Install
        },
    );
    report_failures(ctx, &failures);
    if let Err(e) = outcome {
        ctx.say(&format!("  {}", ctx.bold("FAILED")));
        ctx.err(&format!("nomo-ai: Nomo — FAILED\n  {e}"));
        return 1;
    }
    ctx.say(&format!(
        "  {}",
        if ctx.dry { "ok (dry run)" } else { "ok" }
    ));
    ctx.say("");
    if !args.uninstall && !ctx.dry && !ctx.out.json() {
        let was_paired = ctx.is_paired();
        if !was_paired && ctx.offer_pair(args.yes) {
            ctx.run_pair();
        }
        ctx.summary(&done, ctx.runner, was_paired);
    }
    i32::from(!failures.is_empty() || removal_failed)
}

/// `--desktop-only` (the Windows installer and its uninstaller): Nomo itself into the install folder without
/// starting it, then (`--start-only`) Nomo Desktop started once the installer's files are in place; or Nomo out
/// of the folder. Nothing else: no agent, no pair question, no runtime check (the installer brings its own engine).
fn desktop_only(ctx: &Ctx, args: &Args) -> i32 {
    if !args.uninstall && said_elevated_refusal(ctx, true) {
        return 1;
    }
    let step = if args.uninstall {
        NomoStep::Remove
    } else if args.start_only {
        NomoStep::Start
    } else {
        NomoStep::InstallOnly
    };
    match nomo_step(ctx, step) {
        Ok(()) => {
            ctx.say("  ok");
            0
        }
        Err(e) => {
            ctx.say(&format!("  {}", ctx.bold("FAILED")));
            ctx.err(&format!("nomo-ai: Nomo — FAILED\n  {e}"));
            1
        }
    }
}

/// A bare `uninstall` on Windows, before Nomo itself: what the agents would otherwise keep starting. OpenCode's
/// stub, only one of Nomo's (the same in-process removal as `uninstall --opencode`), when there is one; and for
/// Claude Code, when Claude Code lists Nomo's plugin, its own removal command, printed and not run, as
/// `uninstall --claude` does everywhere: the plugin is in the user's Claude Code, which removes it (a running
/// Claude Code keeps its hooks until it restarts anyway). Pairing stays, as on macOS (`unpair` removes it).
/// True when the OpenCode removal failed.
fn uninstall_agents_windows(ctx: &Ctx) -> bool {
    let mut failed = false;
    if ctx.has_opencode_stub() {
        failed |= ctx.uninstall_one(AgentId::OpenCode);
    }
    if ctx.status(AgentId::Claude).installed.yes() {
        ctx.uninstall_one(AgentId::Claude);
    }
    failed
}

/// Nomo itself on Windows, under its heading: into the install folder (or out of it), with its `--json` row.
/// What [`nomo_step`] does with Nomo itself on Windows.
#[derive(Clone, Copy)]
enum NomoStep {
    /// Into the install folder, Nomo Desktop started (`npx nomo-ai`).
    Install,
    /// Into the install folder, nothing started (the Windows installer, before its own files).
    InstallOnly,
    /// Only start the installed Nomo Desktop (the Windows installer's last step).
    Start,
    /// Out of the install folder.
    Remove,
}

/// Nomo itself, and its row in the report.
fn nomo_step(ctx: &Ctx, step: NomoStep) -> Result<(), String> {
    ctx.say(&ctx.bold("Nomo"));
    let done = |dry: &'static str, done: &'static str| (if ctx.dry { dry } else { done }, None);
    let outcome = match step {
        NomoStep::Remove => ctx.remove_nomo_windows().map(|r| match r {
            Removal::Removed(reason) if ctx.dry => ("would-remove", reason),
            Removal::Removed(reason) => ("removed", reason),
            Removal::NothingThere => ("skipped", Some("nothing to remove")),
        }),
        NomoStep::Start => ctx
            .start_installed_desktop()
            .map(|()| done("would-start", "started")),
        NomoStep::Install | NomoStep::InstallOnly => ctx
            .install_nomo_windows(matches!(step, NomoStep::Install))
            .map(|()| done("would-install", "installed")),
    };
    let (action, reason) = outcome.as_ref().map_or(("failed", None), |done| *done);
    ctx.result(&Report {
        agent: "nomo",
        ok: outcome.is_ok(),
        action,
        update: None,
        reason,
        error: outcome.as_ref().err().map(String::as_str),
        hint: None,
        needs: None,
    });
    outcome.map(|_| ())
}

/// Setup in an Administrator terminal: a deliberate refusal, said calmly (no FAILED), with the exit code still
/// saying nothing was installed. True when it refused.
fn said_elevated_refusal(ctx: &Ctx, installer: bool) -> bool {
    let Some(why) = ctx.refuses_elevated_install(installer) else {
        return false;
    };
    ctx.result(&Report {
        agent: "nomo",
        ok: false,
        action: "failed",
        update: None,
        reason: None,
        error: Some(&why),
        hint: None,
        needs: None,
    });
    // Once, on stderr (where every setup refusal goes), not again under the heading.
    ctx.err(&format!("nomo-ai: Nomo — not installed: {why}"));
    true
}

/// An agent's Windows line (`windows::agent_line`) after `lead`, and its `unsupported` row.
fn unsupported_row(ctx: &Ctx, agent: AgentId, lead: &str) {
    let line = super::windows::agent_line(agent);
    ctx.say(&format!("{lead}{line}"));
    ctx.result(&Report {
        agent: agent.id(),
        ok: false,
        action: "unsupported",
        update: None,
        reason: None,
        error: Some(line),
        hint: None,
        needs: None,
    });
}

/// Detect, pick, run each agent's leg, then [`finish`].
fn install(ctx: &mut Ctx, args: &Args, mut picked: Vec<AgentId>, explicit: bool) -> i32 {
    ctx.runtime_floor();
    // Before any leg: a person (or Nomo Desktop itself) is setting up agents now, so Nomo Desktop's first launch
    // must not set them up again or open a second pairing page (NOM-341). Even a picker answered with nothing
    // is that person's answer.
    if !ctx.dry {
        ctx.mark_agents_set_up();
    }

    let found: Vec<AgentId> = ALL.into_iter().filter(|a| ctx.detect(*a)).collect();
    // The prompt opens with every DETECTED agent ticked (the set --yes installs). Agent flags replace it.
    if !explicit {
        picked.clone_from(&found);
    }
    if !explicit && found.is_empty() {
        for a in ALL {
            ctx.result(&Report {
                agent: a.id(),
                ok: true,
                action: "skipped",
                update: None,
                reason: Some("not found on this machine"),
                error: None,
                hint: None,
                needs: None,
            });
        }
        ctx.err("\nnomo-ai: found no Claude Code, Codex, OpenCode, Cursor, Antigravity, Devin or Muse Code install on this machine.");
        ctx.err("  Looked for `claude`, `codex`, `opencode`, `cursor-agent`, `agy` on PATH and in the usual install folders, and ~/.claude, ~/.codex, ~/.config/opencode, ~/.cursor, ~/.gemini/config.");
        ctx.err("  Name one anyway with --claude / --codex / --opencode / --cursor / --antigravity / --devin / --muse, or --all.");
        return 1;
    }
    // --all leaves out an agent that cannot install without its host and is not here, unless also named.
    let skipped: Vec<AgentId> = if args.all {
        ALL.into_iter()
            .filter(|a| a.skip_undetected_under_all() && !args.named.contains(a) && !ctx.detect(*a))
            .collect()
    } else {
        Vec::new()
    };
    picked.retain(|a| !skipped.contains(a));

    ctx.preflight(&picked, explicit);

    // An agent flag IS the non-interactive signal. Otherwise prompt unless told not to, and refuse to guess
    // when there is no terminal to ask.
    if !explicit && !args.yes {
        if !interactive() {
            ctx.err("\nnomo-ai: not a terminal, so there is nobody to ask.");
            ctx.err("  Pass --yes to install everything detected, or name agents: --claude --codex --opencode --cursor --antigravity --devin --muse / --all.");
            return 2;
        }
        match ctx.choose(&mut picked) {
            // 128 + SIGINT, what the shell itself would report.
            Choice::Interrupt => {
                ctx.say("");
                return 130;
            }
            Choice::Quit => {
                ctx.say("\nnomo-ai: nothing selected — no changes made.");
                return 0;
            }
            Choice::Install => {}
        }
    } else {
        ctx.render(&picked);
    }

    for a in &skipped {
        ctx.say(&format!(
            "{} was not found on this machine — skipped. Name it with --{} to install it anyway.\n",
            a.label(),
            a.id()
        ));
        ctx.result(&Report {
            agent: a.id(),
            ok: true,
            action: "skipped",
            update: None,
            reason: Some("not found on this machine"),
            error: None,
            hint: None,
            needs: None,
        });
    }
    if ctx.git_ref.is_some() {
        ctx.ref_caveat(&picked);
    }
    if ctx.dry {
        ctx.say(&ctx.dim("dry run — nothing will be written\n"));
    }

    let mut failures: Vec<(AgentId, Failure)> = Vec::new();
    let mut done = Vec::new();
    for agent in ALL.into_iter().filter(|a| picked.contains(a)) {
        if agent == AgentId::Cursor {
            ctx.offer_approvals(args.yes);
        }
        match ctx.run_one(agent) {
            Ok(()) => done.push(agent),
            Err(f) => failures.push((agent, f)),
        }
        ctx.say("");
    }
    let app_failed = cfg!(target_os = "macos") && !args.agents_only && mac_app_step(ctx);

    finish(ctx, args, &done, &failures).max(i32::from(app_failed))
}

/// The failed legs again, at the end, where they are read: what went wrong and what to run by hand.
fn report_failures(ctx: &Ctx, failures: &[(AgentId, Failure)]) {
    for (agent, f) in failures {
        ctx.err(&format!("nomo-ai: {} — FAILED", agent.label()));
        ctx.err(&format!(
            "  {}",
            f.error.split('\n').collect::<Vec<_>>().join("\n  ")
        ));
        ctx.err(&format!(
            "  {}",
            f.hint.split('\n').collect::<Vec<_>>().join("\n  ")
        ));
        ctx.err("");
    }
}

/// The failures again (at the end, where they are read), the engine check, the short command, the pair
/// question and "What's left".
fn finish(ctx: &Ctx, args: &Args, done: &[AgentId], failures: &[(AgentId, Failure)]) -> i32 {
    report_failures(ctx, failures);

    // An install that worked but whose engine cannot run here leaves every hook silent: say so once.
    if !done.is_empty() && !ctx.dry {
        let mut roots = vec![ctx.plugin()];
        if let Some(r) = ctx.installed_entry("pair")
            && !roots.contains(&r)
        {
            roots.push(r);
        }
        let mut said: Vec<String> = Vec::new();
        for problem in roots.iter().filter_map(|r| Ctx::engine_problem(r)) {
            if said.contains(&problem) {
                continue;
            }
            ctx.say(&format!("{} {problem}", ctx.bold("Warning:")));
            ctx.say("");
            said.push(problem);
        }
    }
    // The short command: only once Nomo is here (a leg succeeded, or it already was). Never under --json.
    let nomo_here = !done.is_empty() || ALL.into_iter().any(|a| ctx.status(a).installed.yes());
    let short = nomo_here && ctx.install_short_command(args.no_global || ctx.out.json());
    // Recorded for the plugin's own output (status, reset), which names `nomo …` or `bunx nomo-ai …` from it.
    if nomo_here && !ctx.dry {
        let dir = ctx.cc_dir();
        let recorded = crate::base::fsx::create_private_dir_all(std::path::Path::new(&dir))
            .and_then(|()| {
                std::fs::write(
                    format!("{dir}/short-command"),
                    if short { "1\n" } else { "0\n" },
                )
            });
        // Not fatal: without the record, status and reset name both forms.
        if let Err(e) = recorded {
            ctx.err(&format!(
                "nomo-ai: could not record {dir}/short-command: {e}"
            ));
        }
    }
    let cli = if short {
        "nomo".to_owned()
    } else {
        ctx.runner.to_owned()
    };
    if !done.is_empty() && !ctx.dry && !ctx.out.json() {
        let was_paired = ctx.is_paired();
        if !was_paired && ctx.offer_pair(args.yes) {
            ctx.run_pair();
        }
        ctx.summary(done, &cli, was_paired);
    }
    i32::from(!failures.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that prints its version, closes its stdout and keeps running: the version counts, and the
    /// probe returns at once instead of waiting for it to exit.
    #[cfg(unix)]
    #[test]
    fn a_version_probe_never_waits_on_a_child_that_keeps_running() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::base::fsx::testdir::TestDir::new("probe-version");
        let program = dir.path().join("lingers");
        std::fs::write(&program, "#!/bin/sh\necho 9.9.9\nexec >&-\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = std::time::Instant::now();
        assert_eq!(
            probe_version(&program.to_string_lossy()).as_deref(),
            Some("9.9.9")
        );
        assert!(started.elapsed() < VERSION_WAIT, "{:?}", started.elapsed());
    }

    #[test]
    fn the_runtime_floor_flags_old_bun_and_old_node_22_only() {
        assert!(runtime_floor_warning("bun", "1.4.3").is_some());
        assert!(runtime_floor_warning("bun", "1.4.4").is_none());
        assert!(runtime_floor_warning("node", "v22.23.3").is_some());
        assert!(runtime_floor_warning("node", "v22.23.4").is_none());
        assert!(runtime_floor_warning("node", "v20.1.0").is_none());
        assert!(runtime_floor_warning("bun", "1.4").is_none());
        assert_eq!(
            runtime_floor_warning("bun", "1.2.0").map(|w| w.0),
            Some("bun 1.2.0 is affected by CVE-2026-111497 (brotli decompression)".to_owned())
        );
    }

    /// The help (test/nomo-ai.test.ts until 2.5.8): every uninstall line under the runner's name, the long form
    /// of a leg's uninstall, the hosts' own uninstalls, and the 2.5.8 switches.
    #[test]
    fn the_help_lists_the_uninstall_lines_and_the_app_switches() {
        let mut ctx = Ctx::new(Out::default());
        ctx.cmd = "bunx nomo-ai".to_owned();
        let help = ctx.usage();
        for line in [
            "  bunx nomo-ai uninstall --cursor        Nomo's entries in ~/.cursor/hooks.json + /nomo-* skills",
            "  bunx nomo-ai uninstall --antigravity   the \"nomo\" block in ~/.gemini/config/hooks.json + plugin",
            "  bunx nomo-ai uninstall --devin         Nomo's hooks in ~/.config/devin/config.json + /nomo-* skills",
            "  (the same as: nomo setup <agent>-install --uninstall)",
            "  bunx nomo-ai uninstall --opencode      the plugin stub ~/.config/opencode/plugins/nomo.js + /nomo-* commands",
            "  Claude Code   claude plugin uninstall nomo-cc@nomo",
            "  --devin                 Devin (CLI + Devin Desktop's Devin Local)",
            "  --muse                  Muse Code (Meta's muse CLI)",
            "  bunx nomo-ai uninstall --muse          Nomo's hooks in ~/.config/muse/settings.json",
            "      --from <folder>     fill ~/.nomo from this plugin folder (the Nomo app's own copy)",
            "      --json              for the Nomo app and installers: no prompts, never pairs; one",
            "      --agents-only       the agents only, not the Nomo app itself (the Nomo app's own runs)",
        ] {
            assert!(help.lines().any(|l| l == line), "missing: {line}\n{help}");
        }
        assert!(help.contains("\n  bunx nomo-ai unpair "));
        assert!(!help.contains("delete ~/.config/opencode"));
    }

    /// The Windows installer's switches: `--desktop-only` and `--sha256` in both spellings; with an agent, or off
    /// Windows, refused before anything runs.
    #[test]
    fn the_installer_switches_parse_and_refuse_agents() {
        let words = |w: &[&str]| w.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let mut ctx = Ctx::new(Out::new(true));
        let Parsed::Run(args) = ctx.parse_args(&words(&["--desktop-only", "--sha256", "a,b"]))
        else {
            panic!("not parsed");
        };
        assert!(args.desktop_only && args.picked.is_empty());
        assert_eq!(ctx.hashes.as_deref(), Some("a,b"));
        let mut ctx = Ctx::new(Out::new(true));
        assert!(matches!(
            ctx.parse_args(&words(&["--sha256=c,d"])),
            Parsed::Run(_)
        ));
        assert_eq!(ctx.hashes.as_deref(), Some("c,d"));
        for bad in [&["--sha256"][..], &["--sha256", "--json"]] {
            let mut ctx = Ctx::new(Out::new(true));
            assert!(
                matches!(
                    ctx.parse_args(&words(bad)),
                    Parsed::NeedsValue("--sha256", _)
                ),
                "{bad:?}"
            );
        }
        let mut ctx = Ctx::new(Out::new(true));
        assert_eq!(
            run(&mut ctx, &words(&["--desktop-only", "--claude", "--json"])),
            2
        );
        // --start-only only as `--desktop-only --start-only`: never alone, with --sha256, or for uninstall.
        let Parsed::Run(args) =
            Ctx::new(Out::new(true)).parse_args(&words(&["--desktop-only", "--start-only"]))
        else {
            panic!("--desktop-only --start-only did not parse");
        };
        assert!(args.desktop_only && args.start_only);
        for bad in [
            &["--start-only", "--json"][..],
            &[
                "--desktop-only",
                "--start-only",
                "--sha256",
                "a,b",
                "--json",
            ],
            &["uninstall", "--desktop-only", "--start-only", "--json"],
        ] {
            let mut ctx = Ctx::new(Out::new(true));
            assert_eq!(run(&mut ctx, &words(bad)), 2, "{bad:?}");
        }
        // --sha256 only beside --desktop-only (refused on every system; off Windows both are).
        let hashes = format!("{},{}", "a".repeat(64), "b".repeat(64));
        let mut ctx = Ctx::new(Out::new(true));
        assert_eq!(
            run(&mut ctx, &words(&["--sha256", &hashes, "--json", "--yes"])),
            2
        );
        #[cfg(not(windows))]
        {
            let mut ctx = Ctx::new(Out::new(true));
            assert_eq!(run(&mut ctx, &words(&["--desktop-only", "--json"])), 2);
        }
    }

    /// `--agents-only` sets agents up; with uninstall it is refused before anything runs or is written.
    #[test]
    fn agents_only_is_refused_with_uninstall() {
        let words = |w: &[&str]| w.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let mut ctx = Ctx::new(Out::new(true));
        assert_eq!(
            run(&mut ctx, &words(&["uninstall", "--agents-only", "--json"])),
            2
        );
        let mut ctx = Ctx::new(Out::new(true));
        assert_eq!(
            run(
                &mut ctx,
                &words(&["--uninstall", "--agents-only", "--claude"])
            ),
            2
        );
        let mut ctx = Ctx::new(Out::new(true));
        let Parsed::Run(args) = ctx.parse_args(&words(&["--agents-only", "--yes"])) else {
            panic!("--agents-only parses");
        };
        assert!(args.agents_only && args.yes);
    }

    /// `--agents-only` (Nomo Desktop's runs) and the installer's switches are opposite halves: any mix is refused
    /// before anything runs, on every system.
    #[test]
    fn agents_only_is_refused_with_the_installer_switches() {
        let words = |w: &[&str]| w.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let hashes = format!("{},{}", "a".repeat(64), "b".repeat(64));
        for bad in [
            &["--agents-only", "--desktop-only", "--json"][..],
            &["--desktop-only", "--agents-only", "--start-only", "--json"],
            &["--agents-only", "--start-only", "--json", "--yes"],
            &["--agents-only", "--sha256", &hashes, "--json", "--yes"],
            &[
                "--agents-only",
                "--desktop-only",
                "--sha256",
                &hashes,
                "--json",
            ],
        ] {
            let mut ctx = Ctx::new(Out::new(true));
            assert_eq!(run(&mut ctx, &words(bad)), 2, "{bad:?}");
        }
    }

    #[test]
    fn value_flags_take_both_spellings() {
        assert_eq!(value_flag("--ref", "--ref"), Some(("--ref", None)));
        assert_eq!(
            value_flag("--ref=v1", "--ref"),
            Some(("--ref", Some("v1".to_owned())))
        );
        assert_eq!(value_flag("--refx", "--ref"), None);
    }
}
