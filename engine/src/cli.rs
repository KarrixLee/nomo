//! The entry table. Names are the frozen `dist/<name>.mjs` / `hook-shim.sh` names (plan section 3.1).
//!
//! Every entry exits 0 whatever happens (the hook contract). An entry not implemented yet still drains its
//! stdin and exits 0; `--entries` names only the implemented ones (the contract with the behaviour suite).

use std::ffi::OsString;

use serde::Serialize;

use crate::agents::Agent;
use crate::base::paths::{StatePaths, StateProblem, process_env};
use crate::base::seams::Seams;
use crate::base::trace::TraceFile;
use crate::base::version::PLUGIN_VERSION;

/// Entries that receive the agent's hook event on stdin. They must drain it: an agent that writes
/// the event into a pipe nobody reads can block or see EPIPE.
const STDIN_ENTRIES: &[&str] = &[
    "cc-status",
    "cc-permission",
    "codex-status",
    "codex-permission",
    "cursor-status",
    "cursor-approve",
    "antigravity-status",
    "antigravity-approve",
    "devin-status",
    "devin-approve",
    "muse-status",
    "muse-approve",
    "muse-ask",
];

/// Entries this build really implements, one per line on `nomo --entries` (the M2 contract with the
/// behaviour suite, plan section 6.2: a case runs only when every entry it uses is
/// listed here). Add a name only when that entry passes its cases.
const IMPLEMENTED: &[&str] = &[
    "cc-status",
    "codex-status",
    "codex-notify",
    "cc-permission",
    "codex-permission",
    "cursor-status",
    "cursor-approve",
    "devin-status",
    "antigravity-status",
    "devin-approve",
    "muse-status",
    "muse-approve",
    "muse-ask",
    "antigravity-approve",
    "pair",
    "unpair",
    "reset",
    "status-cmd",
    "opencode-update",
    "opencode-bridge",
    "cc-watchdog",
    "setup",
    "usage",
];

/// Every entry name (plan section 3.1): a start of any of them keeps the hook shim current, as a start
/// through `run.sh` did (plan 4.1). `--entries`, `--version` and unknown names do not.
const ENTRIES: &[&str] = &[
    "cc-status",
    "cc-permission",
    "codex-status",
    "codex-permission",
    "codex-notify",
    "cursor-status",
    "cursor-approve",
    "antigravity-status",
    "antigravity-approve",
    "devin-status",
    "devin-approve",
    "muse-status",
    "muse-approve",
    "muse-ask",
    "cc-watchdog",
    "pair",
    "unpair",
    "reset",
    "status-cmd",
    "opencode-update",
    "opencode-bridge",
    "usage",
    // Started by a hook in place of the helper when this build is newer than Windows' installed copy.
    crate::desktop::update::ENTRY,
    // `nomo update`: Nomo Desktop's signed self-update on a Windows computer with no agent plugin (NOM-368).
    crate::desktop::self_update::ENTRY,
];

/// The user commands' entry names ([`user_command`]).
const USER_COMMANDS: &[&str] = &[
    "pair",
    "unpair",
    "reset",
    "status-cmd",
    "opencode-update",
    "usage",
    "update",
];

/// One of the user commands, by its entry name.
fn user_command(name: &str, args: &[String]) -> i32 {
    match name {
        "pair" => crate::commands::pair::main(args),
        "unpair" => crate::commands::unpair::main(args),
        "reset" => crate::commands::reset::main(args),
        "status-cmd" => crate::commands::status::main(args),
        "usage" => crate::commands::usage::main(args),
        "update" => crate::desktop::self_update::main(args),
        _ => crate::commands::opencode_update::main(args),
    }
}

/// What `--update-keys` prints for release-build.yml's `update keys` step (NOM-368): `configured` for a real P-256
/// main key, `placeholder` while it is still all zeros, `invalid` for anything else (a mistyped key). Without
/// `configured`, `nomo update` is inert ("not configured"). A word, not an exit code: an engine without this
/// flag exits 0 in silence and must not read as configured.
fn print_update_keys() -> i32 {
    use crate::desktop::update_manifest::{main_key_is_placeholder, release_keys_configured};
    let word = if release_keys_configured() {
        "configured"
    } else if main_key_is_placeholder() {
        "placeholder"
    } else {
        "invalid"
    };
    write_lines(std::iter::once(word));
    0
}

/// `setsid(2)`. Windows has no sessions to leave; how the helper outlives its hook there is NOM-328.
fn leave_hook_session() {
    #[cfg(unix)]
    let _ = rustix::process::setsid();
}

/// What a person may type for an entry: `status` is `status-cmd`, as the short `nomo` command maps it
/// (`setup/commands.rs`). No hook line or shim names `status` (their whitelists stop it first).
fn entry_name(typed: &str) -> &str {
    if typed == "status" {
        "status-cmd"
    } else {
        typed
    }
}

/// The one stderr line for an unknown or missing entry, shown only to a person at a terminal.
fn unknown_command_line(entry: Option<&str>) -> String {
    let commands = if cfg!(windows) {
        "pair, unpair, reset, status, usage, approvals, update"
    } else {
        "pair, unpair, reset, status, usage, approvals"
    };
    match entry {
        Some(name) => format!("nomo: unknown command '{name}' — the commands are {commands}"),
        None => format!("nomo: no command given — the commands are {commands}"),
    }
}

/// An unknown or missing entry: one line on stderr when it is a terminal (a hook's stderr is a pipe), exit 0.
fn unknown_entry(entry: Option<&str>) -> i32 {
    use std::io::{IsTerminal as _, Write as _};
    let mut err = std::io::stderr().lock();
    if err.is_terminal() {
        let _ = writeln!(err, "{}", unknown_command_line(entry));
    }
    0
}

/// `approvals [on|off|status]` typed at the engine itself, as the short `nomo` command takes it.
fn typed_approvals(args: impl Iterator<Item = OsString>) -> i32 {
    use crate::hold::approvals::{Switch, TYPED_USAGE};
    let args: Vec<String> = args.map(|a| a.to_string_lossy().into_owned()).collect();
    if let Some(word) = Switch::typed(&args) {
        return run(Some("cc-permission"), std::iter::once(OsString::from(word)));
    }
    let mut err = std::io::stderr().lock();
    let _ = std::io::Write::write_all(&mut err, format!("{TYPED_USAGE}\n").as_bytes());
    2
}

pub fn run(entry: Option<&str>, args: impl Iterator<Item = OsString>) -> i32 {
    if entry == Some("approvals") {
        return typed_approvals(args);
    }
    let entry = entry.map(entry_name);
    // THE STATE-FOLDER GUARD (plan D93, D94), before anything reads or writes there (the shim upkeep and
    // the panic hook's trace line included): one check for every entry instead of one per caller.
    if let Some(name) = entry.filter(|e| ENTRIES.contains(e)) {
        if let Err((paths, problem)) = enter_state_folder(name) {
            return refuse(name, &paths, problem, args);
        }
    } else {
        install_panic_hook(entry.unwrap_or(""));
    }
    panic_if_asked(entry);
    match entry {
        Some("cc-permission") => permission_entry(Agent::Claude, args),
        Some("codex-permission") => permission_entry(Agent::Codex, args),
        // The helper. Its FIRST action is to leave the hook's session, as Node's `detached: true` did for
        // the TypeScript helper: the hook spawned it as a plain child (a group leader could not call
        // `setsid`), and a terminal or agent closing must never take it down.
        Some("cc-watchdog") => {
            leave_hook_session();
            crate::helper::run::main(args)
        }
        // The OpenCode plugin's engine half (plan 3.9): a long-lived child of the plugin, speaking JSON lines
        // on stdin/stdout until stdin ends.
        Some("opencode-bridge") => crate::opencode_bridge::main(),
        // Windows: bring the installed copy up to this build, then start the helper from it (desktop/update.rs).
        Some(crate::desktop::update::ENTRY) => crate::desktop::update::main(),
        Some("setup") => crate::setup::main(args), // the installer (NOM-340), never an ENTRIES entry
        Some("--entries") => {
            write_lines(IMPLEMENTED.iter().copied());
            0
        }
        // The release workflow's check that it never ships a developer's build: exit 1 for a release.
        Some("--dev-build") => i32::from(!crate::hook::shim_upkeep::DEV_BUILD),
        // Exactly the plugin version (what `x-cc-version` and the pidfile carry), nothing else.
        Some("--version") => {
            write_lines(std::iter::once(PLUGIN_VERSION));
            0
        }
        // The release check's tie between a shipped binary and the source beside it (NOM-266): the stamp
        // build.rs baked from it, which tools/source-stamp.pl recomputes from the checked-out tree.
        Some("--build-stamp") => {
            write_lines(std::iter::once(crate::base::version::BUILD_STAMP));
            0
        }
        // The release check on the owner's self-update key (NOM-368, [`print_update_keys`]).
        Some("--update-keys") => print_update_keys(),
        Some("cursor-status") => {
            if let Some(raw) = crate::hook::read_stdin_event(std::io::stdin().lock()) {
                crate::agents::cursor::run_hook(
                    &crate::hook::HookEnv::from_process(),
                    &process_env,
                    &raw,
                );
            }
            0
        }
        Some("devin-status") => {
            devin_status_entry(args);
            0
        }
        Some("devin-approve") => {
            devin_approve_entry(args);
            0
        }
        Some(name @ ("muse-status" | "muse-approve" | "muse-ask")) => {
            muse_entry(name);
            0
        }
        Some("cursor-approve") => cursor_approve_entry(),
        Some("antigravity-approve") => {
            antigravity_approve_entry();
            0
        }
        Some("antigravity-status") => {
            antigravity_status_entry(args);
            0
        }
        Some(name @ ("cc-status" | "codex-status" | "codex-notify")) => {
            let args: Vec<OsString> = args.collect();
            // `--check` prints the entry's usage and reads nothing. For the notify backstop only as the SOLE
            // argument: a chained notify program's own arguments may say `--check`.
            let check = if name == "codex-notify" {
                args.len() == 1 && args.first().is_some_and(|a| a == "--check")
            } else {
                args.iter().any(|a| a == "--check")
            };
            if check {
                write_lines(std::iter::once(usage(name)));
                return 0;
            }
            match name {
                "cc-status" => run_status_hook(Agent::Claude),
                "codex-status" => run_status_hook(Agent::Codex),
                _ => run_notify_backstop(args),
            }
            0
        }
        // The user commands (M9): interactive, they never read stdin and set their own exit code.
        Some(name) if USER_COMMANDS.contains(&name) => user_command(
            name,
            &args
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
        ),
        Some(name) if STDIN_ENTRIES.contains(&name) => {
            // Errors are swallowed: a hook exits 0 whatever happens (the hook contract).
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            0
        }
        // Unknown or missing entry: exit 0 with stdout empty (an older or newer hook line naming an entry this
        // build lacks must never fail loudly); a person at a terminal gets one hint on stderr.
        _ => unknown_entry(entry),
    }
}

/// Run the state-folder guard for `name` (plan D93, D94, D98), then what every entry start does once the
/// folder is ours: the panic hook, the record of a folder that was open to others, the shim upkeep (forced
/// after such a tighten).
///
/// # Errors
///
/// The state paths and the guard's problem, for [`refuse`].
fn enter_state_folder(name: &str) -> Result<(), (StatePaths, StateProblem)> {
    let paths = StatePaths::from_env(&process_env);
    let seams = Seams::from_env(&process_env);
    let opened = match paths.guard(seams.state_uid()) {
        Ok(opened) => opened,
        Err(problem) => return Err((paths, problem)),
    };
    // A folder that is here now is never made again by this process if it goes away (D88).
    crate::base::fsx::keep_state_root(paths.root());
    install_panic_hook(name);
    paths.record_opened(seams.clock.now(), &opened);
    crate::hook::shim_upkeep::keep_shim_current(&process_env, !opened.is_empty());
    Ok(())
}

/// An entry whose state folder failed the guard (plan D93) reads, writes and sends nothing there, and the
/// agent is left undisturbed: a hook drains its stdin and exits 0 with nothing on stdout (an approval
/// hook gives no opinion, so the agent asks on the computer; Antigravity's wrapper contract still gets its
/// one fallback line), the helper and the OpenCode bridge exit at once, and a command says why (exit 1).
fn refuse(
    entry: &str,
    paths: &StatePaths,
    problem: StateProblem,
    mut args: impl Iterator<Item = OsString>,
) -> i32 {
    let command = match entry {
        name if USER_COMMANDS.contains(&name) => true,
        "cc-permission" | "codex-permission" => args
            .next()
            .is_some_and(|a| crate::hold::approvals::Switch::parse(a.to_str()).is_some()),
        _ => false,
    };
    if command {
        let folder = if problem.folder == "state" {
            paths.root().to_owned()
        } else {
            paths.root().join(problem.folder)
        };
        let again = match entry {
            "status-cmd" => "run status again",
            "pair" => "run pair again",
            _ => "try again",
        };
        let line =
            crate::commands::refused_folder_line(paths.root(), &folder, problem.problem, again);
        write_lines(std::iter::once(
            format!("{line} Nothing was changed.").as_str(),
        ));
        return 1;
    }
    if STDIN_ENTRIES.contains(&entry) {
        // Errors are swallowed: a hook exits 0 whatever happens (the hook contract).
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
    }
    if entry == "antigravity-approve" {
        print_and_exit(crate::agents::antigravity::approval::FALLBACK_LINE);
    }
    // Cursor runs this entry `failClosed`: nothing on stdout would block the command, not ask about it.
    if entry == "cursor-approve" {
        print_and_exit(crate::agents::cursor_approval::ASK);
    }
    0
}

/// The `--check` usage line of an implemented hook entry.
fn usage(entry: &str) -> &'static str {
    match entry {
        "cc-status" => {
            "usage: cc-status  — the Claude Code status hook: reads one hook event (JSON) on stdin, prints nothing (but a phone interrupt's stop line), always exits 0"
        }
        "codex-status" => {
            "usage: codex-status  — the Codex status hook: reads one hook event (JSON) on stdin, prints nothing, always exits 0"
        }
        _ => {
            "usage: codex-notify [-- <chained notify program…>] <json>  — the Codex turn-complete backstop: the payload is the last argument; prints nothing, always exits 0"
        }
    }
}

/// `codex-notify`: the payload is the LAST argument (Codex appends exactly one JSON argument; `hook-shim.sh`
/// may put a chained program before it).
fn run_notify_backstop(args: Vec<OsString>) {
    let payload = args.into_iter().last().unwrap_or_default();
    crate::hook::notify::run_notify(
        &crate::hook::HookEnv::from_process(),
        &payload.to_string_lossy(),
    );
}

/// `cc-permission` / `codex-permission` (`entries/cc-permission.ts`, `codex-permission.ts`): `--check`
/// anywhere prints the usage line; `off|on|status` as the first argument is the approvals switch;
/// anything else is the `PermissionRequest` hold. Always exits 0 (the switch's `off` aside, see there).
fn permission_entry(agent: Agent, args: impl Iterator<Item = OsString>) -> i32 {
    use crate::hold::approvals;
    let args: Vec<OsString> = args.collect();
    if args.iter().any(|a| a == "--check") {
        let usage = match agent {
            Agent::Codex => {
                "usage: codex-permission [off|on|status]  — Codex PermissionRequest hook; off/on/status toggle the local no-hold escape hatch (pause/resume remote approvals on this computer — shared with Claude Code)"
            }
            _ => {
                "usage: cc-permission [off|on|status]  — PermissionRequest hook; off/on/status toggle the local no-hold escape hatch (pause/resume remote approvals on this computer)"
            }
        };
        write_lines(std::iter::once(usage));
        return 0;
    }
    let paths = StatePaths::from_env(&process_env);
    if let Some(switch) = approvals::Switch::parse(args.first().and_then(|a| a.to_str())) {
        return approvals::run(&paths, switch);
    }
    hold_entry(agent, paths)
}

/// The hold path of a permission entry: run the hold, then make sure its one line reached the pipe whole.
///
/// FLUSH BEFORE EXIT: the line can exceed the pipe buffer (an `ExitPlanMode` allow echoes the whole plan),
/// and a process that exits mid-write truncates it at the buffer size; a truncated line is no decision at
/// all. So the line is written from the moment it is decided (the record settle and marker retirement run
/// meanwhile, as in TypeScript), and the exit waits for the write, bounded at 1 s so a reader that never
/// reads cannot hang the hook (TypeScript's unref'd 1000 ms timer).
fn hold_entry(agent: Agent, paths: StatePaths) -> i32 {
    use crate::hold::run::{HoldCall, HoldEnv, Stdin, run_hold, trace_exit_event};
    // WINDOWS: no signal reaches a Claude hold there (NOM-328), so a Claude Code that dies (its window closed)
    // would leave the card live for good. Claude Code is the hook's direct parent (exec form, no shell between:
    // device pass 2026-12-12), so its death is the hold's `abandoned`, as SIGTERM/SIGHUP are on Unix. Pinned by
    // pid AND start time, so a reused pid never keeps the hold open. Unix keeps HD-62: the signal path.
    #[cfg(windows)]
    let parent_at_start = (agent == Agent::Claude).then(crate::base::procs::ParentAtStart::read);
    #[cfg(windows)]
    let mut parent_gone = || {
        parent_at_start
            .as_ref()
            .is_some_and(crate::base::procs::ParentAtStart::gone)
    };
    #[cfg(windows)]
    let abandoned: Option<&mut dyn FnMut() -> bool> = Some(&mut parent_gone);
    #[cfg(unix)]
    let abandoned: Option<&mut dyn FnMut() -> bool> = None;
    let seams = Seams::from_env(&process_env);
    let clock = seams.clock;
    let mut writer: Option<(std::time::Instant, std::sync::mpsc::Receiver<()>)> = None;
    let mut emit = |line: String| {
        let (done, finished) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        std::thread::spawn(move || {
            use std::io::Write as _;
            let mut out = std::io::stdout().lock();
            // A closed stdout (EPIPE) is not an error: the reader is gone, exit 0 regardless.
            let _ = out
                .write_all(line.as_bytes())
                .and_then(|()| out.write_all(b"\n"))
                .and_then(|()| out.flush());
            let _ = done.send(());
        });
        writer = Some((started, finished));
    };
    // Paused approvals or a free pairing: the hold steps aside for the plain attention event (`runHook`,
    // which reads stdin itself).
    let mut delegate = || run_status_hook(agent);
    let env = HoldEnv {
        paths,
        seams,
        env: &process_env,
    };
    run_hold(
        &mut HoldCall {
            agent,
            stdin: Stdin::Process,
            delegate: &mut delegate,
            emit: &mut emit,
            deadline_at: None,
            abandoned,
            stop: None,
            grant: None,
            detail: None,
            card_extra: None,
            exact: None,
            hold_id: None,
            request_id: None,
            on_granted: None,
        },
        &env,
    );
    if let Some((started, finished)) = writer {
        let bound = std::time::Duration::from_millis(1000);
        let _ = finished.recv_timeout(bound.saturating_sub(started.elapsed()));
    }
    trace_exit_event(&env.paths, clock, 0);
    0
}

/// The plugin root this binary runs from (`<root>/bin/nomo-<platform>` → `<root>`), with symbolic links
/// resolved: Nomo's own skill commands are rebuilt under it byte for byte. TypeScript's root was the
/// bundle's `<root>/dist/<entry>.mjs` → `<root>`, and Node and Bun both report a main module by its REAL
/// path (so did the installer that wrote the skill files); `current_exe` on macOS is the path as invoked,
/// hence the canonicalize.
pub fn plugin_root() -> String {
    std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .and_then(|exe| {
            exe.parent()?
                .parent()
                .map(|r| r.to_string_lossy().into_owned())
        })
        .unwrap_or_default()
}

/// Print an approval hook's one line (when there is one) and exit 0 once it is written, bounded at 1 s so a
/// reader that never reads cannot hang the hook. An empty line is no write at all.
fn print_and_exit(line: &str) -> ! {
    if !line.is_empty() {
        let (done, finished) = std::sync::mpsc::channel();
        let text = format!("{line}\n");
        std::thread::spawn(move || {
            use std::io::Write as _;
            let mut out = std::io::stdout().lock();
            // A closed stdout (EPIPE) is not an error: the reader is gone.
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            let _ = done.send(());
        });
        let _ = finished.recv_timeout(std::time::Duration::from_millis(1000));
    }
    std::process::exit(0)
}

/// Start the entry's own cap: past it the hook prints `fallback` (or nothing) and exits, whatever the hold
/// is doing. Each layer sits strictly inside the next (hold deadline < this cap < the agent's timeout).
fn start_entry_cap(cap_ms: f64, fallback: &'static str) {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a non-negative budget below a day"
    )]
    let cap = std::time::Duration::from_millis(cap_ms as u64);
    std::thread::spawn(move || {
        std::thread::sleep(cap);
        print_and_exit(fallback);
    });
}

/// `devin-approve` (`entries/devin-approve.ts`): at most one decision line, and NOTHING (Devin's own
/// prompt) on every path without a phone answer, its own cap included. No signal handler here: the hold
/// owns the one signal path (NOM-234). Devin gives up by `SIGKILLing` our parent shell (`; exit 0` keeps one
/// between), which the hold sees as the parent going away (`ParentAtStart`).
fn devin_approve_entry(args: impl Iterator<Item = OsString>) {
    use crate::agents::devin::approval as devin;
    let parent_at_start = crate::base::procs::ParentAtStart::read();
    let args: Vec<String> = args.map(|a| a.to_string_lossy().into_owned()).collect();
    let cap = crate::base::seams::lower_only_ms(
        &process_env,
        "NOMO_APPROVE_ENTRY_CAP_MS",
        f64::from(devin::ENTRY_CAP_MS),
    );
    start_entry_cap(cap, "");
    let Some(raw) = crate::hook::read_stdin_event(std::io::stdin().lock()) else {
        print_and_exit("");
    };
    // The native plugin's copy goes quiet (no card, no opinion) while `nomo-ai --devin`'s is installed.
    if crate::agents::devin::hook::plugin_stands_down(&args, &process_env) {
        print_and_exit("");
    }
    let deadline = crate::base::seams::lower_only_ms(
        &process_env,
        "NOMO_APPROVE_HOLD_DEADLINE_MS",
        f64::from(devin::HOLD_DEADLINE_MS),
    );
    let mut gone = false;
    let mut abandoned = || {
        gone = gone || parent_at_start.gone();
        gone
    };
    let line = devin::run_approval(
        &crate::hook::HookEnv::from_process(),
        &process_env,
        &raw,
        &plugin_root(),
        &mut abandoned,
        deadline,
    );
    print_and_exit(&line);
}

/// `devin-status`.
fn devin_status_entry(args: impl Iterator<Item = OsString>) {
    let args: Vec<String> = args.map(|a| a.to_string_lossy().into_owned()).collect();
    if let Some(raw) = crate::hook::read_stdin_event(std::io::stdin().lock())
        // The native plugin's copy goes quiet while `nomo-ai --devin`'s is installed.
        && !crate::agents::devin::hook::plugin_stands_down(&args, &process_env)
    {
        crate::agents::devin::hook::run_hook(
            &crate::hook::HookEnv::from_process(),
            &process_env,
            &raw,
            &mut std::io::stdout().lock(),
        );
    }
}

/// The three hook lines of Muse Code (`agents/muse/`).
fn muse_entry(name: &str) {
    use crate::agents::muse::{approval, ask, hook};
    match name {
        "muse-approve" => muse_hold_entry(
            approval::run_approval,
            approval::ENTRY_CAP_MS,
            approval::HOLD_DEADLINE_MS,
        ),
        "muse-ask" => muse_hold_entry(
            |env, lookup, raw, gone, deadline| {
                ask::run_ask(env, lookup, raw, gone, deadline);
                String::new()
            },
            ask::ENTRY_CAP_MS,
            ask::HOLD_DEADLINE_MS,
        ),
        _ => {
            if let Some(raw) = crate::hook::read_stdin_event(std::io::stdin().lock()) {
                hook::run_hook(&crate::hook::HookEnv::from_process(), &process_env, &raw);
            }
        }
    }
}

/// A Muse Code hook that may wait for the phone: `(env, lookup, stdin, gone, deadline_ms) -> line`.
type MuseHold = fn(
    &crate::hook::HookEnv,
    &dyn Fn(&str) -> Option<String>,
    &str,
    &mut dyn FnMut() -> bool,
    f64,
) -> String;

/// `muse-approve` and `muse-ask`: at most one decision line (never one from `muse-ask`), and NOTHING on every
/// path without a phone answer, the entry's own cap included. No signal handler: the hold owns the one signal
/// path. Muse gives up by ending the shell in between (Esc, the session's end), which shows as our parent
/// going away.
fn muse_hold_entry(run: MuseHold, cap_ms: u32, deadline_ms: u32) -> ! {
    let parent_at_start = crate::base::procs::ParentAtStart::read();
    let cap = crate::base::seams::lower_only_ms(
        &process_env,
        "NOMO_APPROVE_ENTRY_CAP_MS",
        f64::from(cap_ms),
    );
    start_entry_cap(cap, "");
    let Some(raw) = crate::hook::read_stdin_event(std::io::stdin().lock()) else {
        print_and_exit("");
    };
    let deadline = crate::base::seams::lower_only_ms(
        &process_env,
        "NOMO_APPROVE_HOLD_DEADLINE_MS",
        f64::from(deadline_ms),
    );
    let mut gone = false;
    let mut abandoned = || {
        gone = gone || parent_at_start.gone();
        gone
    };
    let line = run(
        &crate::hook::HookEnv::from_process(),
        &process_env,
        &raw,
        &mut abandoned,
        deadline,
    );
    print_and_exit(&line);
}

/// `cursor-approve` (NOM-289, the opt-in phone gate): EXACTLY one answer line, `{"permission":"ask"}` (Cursor's
/// own prompt) on every path without a phone answer, its own cap included. No signal handler: the hold owns
/// the one signal path; Cursor giving up on the hook shows as the parent going away (the hook line `exec`s us).
fn cursor_approve_entry() -> ! {
    use crate::agents::cursor_approval as cursor;
    let parent_at_start = crate::base::procs::ParentAtStart::read();
    let cap = crate::base::seams::lower_only_ms(
        &process_env,
        "NOMO_APPROVE_ENTRY_CAP_MS",
        f64::from(cursor::ENTRY_CAP_MS),
    );
    start_entry_cap(cap, cursor::ASK);
    let Some(raw) = crate::hook::read_stdin_event(std::io::stdin().lock()) else {
        print_and_exit(cursor::ASK);
    };
    let deadline = crate::base::seams::lower_only_ms(
        &process_env,
        "NOMO_APPROVE_HOLD_DEADLINE_MS",
        f64::from(cursor::HOLD_DEADLINE_MS),
    );
    let mut gone = false;
    let mut abandoned = || {
        gone = gone || parent_at_start.gone();
        gone
    };
    let line = cursor::run_approval(
        &crate::hook::HookEnv::from_process(),
        &process_env,
        &raw,
        &mut abandoned,
        deadline,
    );
    print_and_exit(&line);
}

/// `antigravity-approve` (`entries/antigravity-approve.ts`), run by antigravity-approve.sh: EXACTLY one
/// decision line, the fallback `{"decision":"allow"}` on every path without a phone answer, its own cap
/// included. No signal handler: the wrapper's trap SIGTERMs us and the hold's one signal path withdraws
/// the card.
fn antigravity_approve_entry() {
    use crate::agents::antigravity::approval as agy;
    let parent_at_start = crate::base::procs::ParentAtStart::read();
    let cap = crate::base::seams::lower_only_ms(
        &process_env,
        "NOMO_APPROVE_ENTRY_CAP_MS",
        f64::from(agy::ENTRY_CAP_MS),
    );
    start_entry_cap(cap, agy::FALLBACK_LINE);
    let Some(raw) = crate::hook::read_stdin_event(std::io::stdin().lock()) else {
        print_and_exit(agy::FALLBACK_LINE);
    };
    let deadline = crate::base::seams::lower_only_ms(
        &process_env,
        "NOMO_APPROVE_HOLD_DEADLINE_MS",
        f64::from(agy::HOLD_DEADLINE_MS),
    );
    let mut gone = false;
    let mut abandoned = || {
        gone = gone || parent_at_start.gone();
        gone
    };
    let line = agy::run_approval(
        &crate::hook::HookEnv::from_process(),
        &process_env,
        &raw,
        &plugin_root(),
        &mut abandoned,
        deadline,
    );
    print_and_exit(&line);
}

/// `antigravity-status <Event>` (`entries/antigravity-status.ts`): never outlives its hard cap, well
/// under the 10 s timeout the installer registers (one 2 s POST, a 300 ms title read, the ancestor walk).
/// Run by antigravity-hook.sh, which prints the `{}` Antigravity requires: this prints nothing but the one
/// answer line of a synchronous run (`NOMO_AGY_SYNC=1`).
fn antigravity_status_entry(mut args: impl Iterator<Item = OsString>) {
    const HARD_CAP: std::time::Duration = std::time::Duration::from_millis(4_000);
    std::thread::spawn(|| {
        std::thread::sleep(HARD_CAP);
        std::process::exit(0);
    });
    let event = args.next().map(|a| a.to_string_lossy().into_owned());
    let Some(raw) = crate::hook::read_stdin_event(std::io::stdin().lock()) else {
        return;
    };
    crate::agents::antigravity::hook::run_hook(
        &crate::hook::HookEnv::from_process(),
        &process_env,
        &raw,
        event.as_deref(),
        // Set by our own plugin/scripts/antigravity-hook.sh for a run that may answer the event.
        process_env("NOMO_AGY_SYNC").as_deref() == Some("1"),
        &mut std::io::stdout().lock(),
    );
}

/// `cc-status` / `codex-status`: read the event from stdin (bounded, plan 5.6 D13) and run the pipeline.
fn run_status_hook(agent: Agent) {
    let Some(raw) = crate::hook::read_stdin_event(std::io::stdin().lock()) else {
        return;
    };
    let env = crate::hook::HookEnv::from_process();
    crate::hook::run::run_hook(&env, agent, &raw, &mut std::io::stdout().lock());
}

/// The one trace line a panic leaves. Only the entry and the source location: never the panic message,
/// which could carry data from the event (a title, a path) or worse (RUST-STYLE section 6).
#[derive(Serialize)]
struct PanicTrace<'a> {
    event: &'static str,
    entry: &'a str,
    at: Option<String>,
}

/// "Hooks never fail loudly" (plan 3.4): the release profile aborts on panic, so before the abort this
/// hook writes one line to `session-trace.log` and exits 0 with nothing on stdout. Engine code denies
/// `panic!`/`unwrap`/`expect` by lint; this is the net for anything left (a dependency, an arithmetic
/// overflow check in a debug build).
fn install_panic_hook(entry: &str) {
    let entry = entry.to_owned();
    std::panic::set_hook(Box::new(move |info| {
        let paths = StatePaths::from_env(&process_env);
        let now = Seams::from_env(&process_env).clock.now();
        let at = info.location().map(|l| panic_location(l.file(), l.line()));
        TraceFile::new(paths.session_trace()).write(
            now,
            &PanicTrace {
                event: "panic",
                entry: &entry,
                at,
            },
        );
        std::process::exit(0);
    }));
}

/// The test switch `NOMO_TEST_PANIC=<entry>` (BS-NEW-14): that entry panics at once, so the suite can see
/// the panic hook turn a crash into one trace line, exit 0 and empty stdout. One environment lookup; with
/// the variable unset (every real run) it does nothing.
fn panic_if_asked(entry: Option<&str>) {
    let asked = entry.is_some_and(|e| process_env("NOMO_TEST_PANIC").as_deref() == Some(e));
    assert!(!asked, "NOMO_TEST_PANIC");
}

/// A panic location without any directory above the source tree: the last two path components and the
/// line (`base/json.rs:42`). Dependencies' locations are absolute paths into the builder's cargo home, and
/// the trace must not carry a home directory whatever flags the binary was built with (review N2).
fn panic_location(file: &str, line: u32) -> String {
    let mut parts = file.rsplit(['/', '\\']).filter(|p| !p.is_empty());
    let name = parts.next().unwrap_or("?");
    match parts.next() {
        Some(dir) => format!("{dir}/{name}:{line}"),
        None => format!("{name}:{line}"),
    }
}

/// Write lines to stdout on purpose, ignoring a closed pipe. `println!` panics when the reader has
/// gone (EPIPE), and an engine entry must never fail loudly (RUST-STYLE.md section 2).
fn write_lines<'a>(lines: impl Iterator<Item = &'a str>) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    for line in lines {
        if writeln!(out, "{line}").is_err() {
            return;
        }
    }
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::{entry_name, panic_location, unknown_command_line};

    /// `nomo status` runs the status report, like the short command; every other name is unchanged.
    #[test]
    fn status_is_the_status_report() {
        assert_eq!(entry_name("status"), "status-cmd");
        for name in ["status-cmd", "cc-status", "pair", "statuss", ""] {
            assert_eq!(entry_name(name), name);
        }
    }

    /// The hint names the command and what a person can type instead.
    #[test]
    fn an_unknown_command_names_the_commands() {
        let line = unknown_command_line(Some("statsu"));
        assert!(
            line.starts_with("nomo: unknown command 'statsu' — the commands are pair, unpair, reset, status, usage, approvals"),
            "{line}"
        );
        assert_eq!(line.ends_with(", update"), cfg!(windows), "{line}");
        assert!(unknown_command_line(None).starts_with("nomo: no command given — "));
    }

    #[test]
    fn panic_locations_carry_no_home_path() {
        assert_eq!(
            panic_location(
                "/Users/someone/.cargo/registry/src/index.crates.io-x/serde_json-1.0.154/src/de.rs",
                7
            ),
            "src/de.rs:7"
        );
        assert_eq!(panic_location("src/base/json.rs", 42), "base/json.rs:42");
        assert_eq!(panic_location("main.rs", 1), "main.rs:1");
        assert!(!panic_location("/home/ci/work/nomo/engine/src/cli.rs", 3).contains("home"));
    }

    /// HD-05: host wiring in the plugin manifests the permission entries ship with. Claude's
    /// `PermissionRequest` group has NO matcher (match-all, NOM-170: a "Bash" matcher drops a Monitor
    /// Allow) and a 86400 s timeout; Codex's has a 3600 s timeout; `cc-permission` / `codex-permission`
    /// are wired under `PermissionRequest` and nowhere else (cc-status.test.ts › manifest tests).
    #[test]
    fn permission_request_manifest_wiring() {
        for (manifest, entry, timeout) in [
            ("hooks.json", "cc-permission", 86_400),
            ("codex-hooks.json", "codex-permission", 3600),
        ] {
            let path = format!("{}/../plugin/hooks/{manifest}", env!("CARGO_MANIFEST_DIR"));
            let doc: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let hooks = doc["hooks"].as_object().unwrap();
            let groups = hooks["PermissionRequest"].as_array().unwrap();
            assert_eq!(groups.len(), 1, "{manifest}");
            let group = &groups[0];
            assert!(group.get("matcher").is_none(), "{manifest}: match-all");
            let commands = group["hooks"].as_array().unwrap();
            assert_eq!(commands.len(), 1, "{manifest}");
            assert_eq!(commands[0]["timeout"], timeout, "{manifest}");
            // Claude's hooks are exec form (NOM-333): the entry is the launcher's one argument. Codex's shell
            // line names it to the shim fallback as its own argv word.
            let names_entry = match commands[0].get("args") {
                Some(args) => *args == serde_json::json!([entry]),
                None => commands[0]["command"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("\"$NOMOS\" {entry};")),
            };
            assert!(names_entry, "{manifest}");
            let deciders: Vec<&str> = hooks
                .iter()
                .filter(|(_, groups)| groups.to_string().contains(entry))
                .map(|(event, _)| event.as_str())
                .collect();
            assert_eq!(deciders, ["PermissionRequest"], "{manifest}");
        }
    }

    /// HD-45 / HD-62 (structural): the ONE place Claude and Codex holds are built (`hold_entry`, behind
    /// `cc-permission` / `codex-permission`) passes no deadline, no `abandoned` probe on Unix (so no
    /// parent-death exit there: the signal path covers it) and no phone-Stop probe: such a hold ends only by
    /// an answer, a terminal record, a give-up rule, a local answer or the process's death. On Windows a
    /// Claude hold's `abandoned` is its parent's death (no signals there). The poll loop's behaviour with these
    /// unset is `hold::run::tests::a_claude_or_codex_hold_polls_until_terminal`.
    #[test]
    fn claude_codex_holds_are_uncapped() {
        let source = include_str!("cli.rs");
        assert!(source.contains(
            "Some(\"cc-permission\") => permission_entry(Agent::Claude, args),\n        Some(\"codex-permission\") => permission_entry(Agent::Codex, args),"
        ));
        let start = source.find("\nfn hold_entry(").unwrap();
        let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
        assert_eq!(body.matches("run_hold(").count(), 1);
        for field in [
            "deadline_at: None,",
            "#[cfg(unix)]\n    let abandoned: Option<&mut dyn FnMut() -> bool> = None;",
            "(agent == Agent::Claude).then(crate::base::procs::ParentAtStart::read)",
            "abandoned,\n",
            "stop: None,",
        ] {
            assert!(body.contains(field), "hold_entry must pass `{field}`");
        }
    }
}
