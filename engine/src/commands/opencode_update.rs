//! `opencode-update`: what `/nomo-update` runs, and the ONE implementation of "is there a newer nomo for
//! OpenCode" (`bin/nomo-ai.mjs` shells out to this entry rather than growing a second copy)
//! (`entries/opencode-update.ts`).
//!
//! WHY THIS EXISTS AT ALL. Claude Code and Codex update through their hosts. OpenCode has neither: it
//! auto-discovers a plugin file and imports it, so the checkout IS the version and updating means pulling
//! it. That mechanism used to live in the docs, which is the tell that it had leaked into the UX.
//!
//! CHECK FIRST, THEN UPDATE. `git fetch` (touches nothing in the working tree), read the target version out
//! of the remote side with `git show <upstream>:…` (no checkout, no reset), and only then decide. The common
//! case is "nothing to do", and that path must not modify a working tree or ask for a restart it does not
//! need. When there IS an update the user sees `2.1.21 → 2.1.23` BEFORE it happens.
//!
//! THE STUB IS THE AUTHORITY, not this binary's location and not the root baked into the command file:
//! `~/.config/opencode/plugins/nomo.js` re-exports `<plugin-root>/dist/opencode.js`, which is what OpenCode
//! actually imports, so it is the only honest answer to "which checkout am I updating?".
//!
//! LOUD ON FAILURE, deliberately unlike the hooks: this is a command the user typed on purpose, so every
//! refusal names what is wrong AND the command to run by hand.

use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::base::fsx::{self, ReadError};
use crate::base::json::{LenientStr, from_object_text};
use crate::base::jsstr::js_trim;
use crate::base::paths::{
    node, opencode_stub_paths, opencode_stub_target, process_env, remote_is_ours,
};
use crate::base::places::is_far;

use super::print;

/// The manifest the build takes `PLUGIN_VERSION` from, relative to the repository root: reading the SAME
/// file is what makes this number agree with the `x-cc-version` the worker sees (and the app's banner).
const VERSION_MANIFEST: &str = "plugin/.claude-plugin/plugin.json";

/// A stub is a two-line file and a manifest a few hundred bytes; past this neither is read (D58).
const READ_LIMIT: usize = 1024 * 1024;

const USAGE: &str = "usage: opencode-update [--dry-run] [--global] [--check]  — pull the checkout OpenCode loads Nomo from, then re-run its installer (--dry-run reports the verdict and changes nothing)";

/// The engine file a plugin folder ships for this computer, `<plugin>/bin/<this>` (the name run.sh and
/// tools/dev-bin.sh pick). The installer is `<that binary> setup opencode-install` (NOM-340).
const ENGINE_FILE: &str = if cfg!(windows) {
    "nomo-windows-x86_64.exe"
} else if cfg!(target_os = "macos") {
    "nomo-darwin"
} else if cfg!(target_arch = "aarch64") {
    "nomo-linux-aarch64"
} else {
    "nomo-linux-x86_64"
};

/// The installer command line for the plugin folder `plugin`.
fn installer(plugin: &str) -> String {
    format!("{plugin}/bin/{ENGINE_FILE} setup opencode-install")
}

const RESTART: &str = "Restart OpenCode — plugins are imported once at server start, so this one is still running the old copy.";

/// One `git -C <dir> …` run: exit status (127 when git could not be started, 1 when killed by a signal)
/// and both streams, trimmed as TypeScript's `.trim()` did.
#[derive(Debug, Default)]
pub struct GitRun {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

/// How a check runs git; tests pass a scripted stand-in.
pub type Git<'a> = dyn Fn(&str, &[&str]) -> GitRun + 'a;

fn real_git(dir: &str, args: &[&str]) -> GitRun {
    // Resolved on an absolute PATH entry (plan D86): the command runs in the user's project folder.
    let git = crate::base::program::find_program("git", &crate::base::paths::process_env);
    match git.and_then(|git| {
        Command::new(git)
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
    }) {
        Ok(out) => GitRun {
            status: out.status.code().unwrap_or(1),
            stdout: js_trim(&String::from_utf8_lossy(&out.stdout)).to_owned(),
            stderr: js_trim(&String::from_utf8_lossy(&out.stderr)).to_owned(),
        },
        Err(e) => GitRun {
            status: 127,
            stdout: String::new(),
            stderr: e.to_string(),
        },
    }
}

/// Where to look and what to name (`UpdateDeps`).
#[derive(Debug)]
pub struct UpdateEnv<'a> {
    /// Candidate global stub paths (`opencodeStubPaths()`).
    pub stub_paths: &'a [String],
    /// The project OpenCode would also load from (`<cwd>/.opencode`).
    pub cwd: &'a str,
    /// Global scope only: never read `<cwd>/.opencode` (`bin/nomo-ai.mjs` passes `--global`, so the folder
    /// somebody ran `bunx nomo-ai` from cannot name the checkout that gets pulled and whose installer runs).
    pub global: bool,
    /// The plugin root this binary runs from: its `bin/<engine> setup opencode-install` is the installer to
    /// name when no checkout resolves.
    pub plugin_root: &'a str,
}

/// What the check found (`UpdateCheck`). `line` is the one sentence a human reads; a refusal always carries
/// its by-hand escape hatch.
#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    Blocked {
        line: String,
        hint: String,
    },
    Current {
        root: String,
        line: String,
    },
    Behind {
        root: String,
        /// The ref a fast-forward lands on (`origin/dev` …).
        upstream: String,
        from: String,
        to: Option<String>,
        /// The stub came from `<cwd>/.opencode`, so the re-install must run there too.
        project: bool,
        line: String,
    },
}

fn blocked(line: String, hint: String) -> Check {
    Check::Blocked { line, hint }
}

#[derive(Deserialize)]
struct Manifest<'a> {
    #[serde(borrow, default)]
    version: LenientStr<'a>,
}

/// The `version` in a plugin manifest (working tree or `git show <ref>:<path>`, the same parse for both
/// sides), or `None` when it is not a JSON object with a non-empty string `version`.
pub fn manifest_version(text: &str) -> Option<String> {
    let mut scratch = None;
    let manifest: Manifest<'_> = from_object_text(text, &mut scratch)?;
    manifest
        .version
        .get()
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// The stub's target, accepted only when it is what the installer writes: an ABSOLUTE
/// `<checkout>/plugin/dist/opencode.js` (its root comes from `pwd -P`). A relative path would resolve
/// against whatever cwd this runs in; a file elsewhere is not a stub we wrote. Nor is one on another computer
/// (Windows; the installer refuses it): a project's own stub could name any.
pub fn accepted_target(stub_text: &str) -> Option<std::borrow::Cow<'_, str>> {
    opencode_stub_target(stub_text)
        .filter(|t| node::is_absolute(t) && !is_far(t) && t.ends_with("/plugin/dist/opencode.js"))
}

/// The first readable stub: `(path, accepted target, project scope)`. A stub too large to be ours reads as
/// present but not a Nomo stub (D58).
fn find_stub(env: &UpdateEnv<'_>) -> Option<(String, Option<String>, bool)> {
    let project = [
        node::join(env.cwd, ".opencode/plugins/nomo.js"),
        node::join(env.cwd, ".opencode/plugin/nomo.js"),
    ];
    let global = env.stub_paths.iter().map(|p| (p.as_str(), false));
    let local = project.iter().map(|p| (p.as_str(), true));
    let candidates: Vec<(&str, bool)> = if env.global {
        global.collect()
    } else {
        global.chain(local).collect()
    };
    candidates.into_iter().find_map(|(path, is_project)| {
        let target = match fsx::read_limited_following(Path::new(path), READ_LIMIT) {
            Ok(text) => accepted_target(&text).map(std::borrow::Cow::into_owned),
            Err(ReadError::TooLarge { .. }) => None,
            Err(ReadError::Io(_)) => return None,
        };
        Some((path.to_owned(), target, is_project))
    })
}

/// `" — <first line of git's stderr>"`, or `"."` when git said nothing.
fn git_why(stderr: &str) -> String {
    match stderr.split('\n').next() {
        Some(first) if !stderr.is_empty() => format!(" — {first}"),
        _ => ".".to_owned(),
    }
}

/// Which checkout, and is it Nomo's own: `(repository root, project scope)`, or the refusal.
fn resolve_checkout(env: &UpdateEnv<'_>, git: &Git<'_>) -> Result<(String, bool), Check> {
    // Which checkout? Global first (what the installer writes by default), then project scope: re-running
    // the installer in the wrong scope would leave the real install untouched and create a second one.
    let install = installer(env.plugin_root);
    let Some((stub, target, project)) = find_stub(env) else {
        let line = if env.global {
            // --global never looks at the cwd, so "nothing here" would mislead a --project user.
            "OpenCode has no global Nomo plugin stub, so there is nothing to update globally. If you installed Nomo into a project, run /nomo-update inside OpenCode there."
        } else {
            "OpenCode has no Nomo plugin stub — nothing here is installed, so there is nothing to update."
        };
        return Err(blocked(line.to_owned(), format!("install it: {install}")));
    };
    let Some(target) = target else {
        return Err(blocked(
            format!("{stub} exists but is not a Nomo stub — something else wrote that file."),
            format!("move it aside, then: {install}"),
        ));
    };
    if !Path::new(&target).exists() {
        // The stub survives a moved or deleted checkout, and OpenCode then fails the import silently,
        // forever. This is the one failure a user cannot diagnose.
        return Err(blocked(
            format!(
                "{stub} points at {target}, which is gone — the checkout was moved or deleted."
            ),
            format!(
                "re-run the installer from wherever your nomo checkout is now:\n  {}",
                installer("<checkout>/plugin")
            ),
        ));
    }

    // <plugin-root>/dist/opencode.js → <plugin-root> → the repository it lives in, asked of git (a checkout
    // is not obliged to keep the plugin folder one level down).
    let plugin_root = node::dirname(&node::dirname(&target));
    // The Nomo app's copy (`nomo setup --from`, marked beside `plugin/`) is the app's to update.
    let app_mark = node::join(&node::dirname(&plugin_root), crate::setup::ctx::APP_MARK);
    if std::path::Path::new(&app_mark).exists() {
        return Err(blocked(
            format!("{plugin_root} is kept by the Nomo app."),
            "the Nomo app updates it: update the app, then restart OpenCode.".to_owned(),
        ));
    }
    let top = git(&plugin_root, &["rev-parse", "--show-toplevel"]);
    if top.status != 0 || top.stdout.is_empty() {
        return Err(blocked(
            format!(
                "{plugin_root} is not a git checkout — this copy of Nomo cannot be updated in place."
            ),
            format!(
                "clone it and re-install:\n  git clone https://github.com/KarrixLee/nomo.git ~/.nomo\n  {}",
                installer("~/.nomo/plugin")
            ),
        ));
    }
    let root = top.stdout;

    // ONLY NOMO'S OWN CHECKOUT. Everything after this runs git in `root` and, on a real update, executes
    // `<root>/plugin/bin/<engine>`, so a stub naming another repository stops here, before
    // `status` in particular (which can run configured hooks).
    let origin = git(&root, &["remote", "get-url", "origin"]);
    let origin_url = js_trim(&origin.stdout);
    if origin.status != 0 || !remote_is_ours(origin_url) {
        let shown = if origin_url.is_empty() {
            "unset"
        } else {
            origin_url
        };
        return Err(blocked(
            format!("{root} is not a Nomo checkout (its origin is {shown}) — it is left alone."),
            "re-install from Nomo's own checkout:\n  bunx nomo-ai --opencode".to_owned(),
        ));
    }

    Ok((root, project))
}

/// `checkUpdate`: fetch, compare and report WITHOUT touching the working tree. Everything that can refuse
/// is decided here, before anything is pulled.
pub fn check_update(env: &UpdateEnv<'_>, git: &Git<'_>) -> Check {
    let (root, project) = match resolve_checkout(env, git) {
        Ok(found) => found,
        Err(refusal) => return refusal,
    };
    let manifest =
        fsx::read_limited_following(Path::new(&node::join(&root, VERSION_MANIFEST)), READ_LIMIT);
    let Some(from) = manifest.ok().as_deref().and_then(manifest_version) else {
        return blocked(
            format!(
                "{root} has no readable {VERSION_MANIFEST} — it does not look like a nomo checkout."
            ),
            format!("check what is there: git -C {root} remote -v"),
        );
    };

    // Refusals, all BEFORE the network.
    // DETACHED IS A PIN, NOT A PROBLEM TO FIX: `bunx nomo-ai --opencode --ref <branch|tag>` leaves the clone
    // detached on purpose so a later plain run will not silently un-pin somebody testing a branch. Same
    // test as the installer: symbolic-ref is empty exactly when HEAD is detached.
    let branch = git(&root, &["symbolic-ref", "--short", "-q", "HEAD"]).stdout;
    if branch.is_empty() {
        let described = git(&root, &["describe", "--tags", "--always"]).stdout;
        let at = if described.is_empty() {
            "?"
        } else {
            &described
        };
        return blocked(
            format!(
                "{root} is detached at {at} — pinned by an earlier --ref install, so it is left alone."
            ),
            format!(
                "a detached HEAD cannot fast-forward. Move the pin, or go back to a branch:\n  bunx nomo-ai --opencode --ref <branch-or-tag>\n  git -C {root} checkout main"
            ),
        );
    }

    let dirty = git(&root, &["status", "--porcelain"]).stdout;
    if !dirty.is_empty() {
        let n = dirty.split('\n').count();
        let s = if n == 1 { "" } else { "s" };
        return blocked(
            format!("{root} has {n} uncommitted change{s} — a pull would fight them."),
            format!("commit or stash them first:\n  git -C {root} status"),
        );
    }

    let upstream = git(
        &root,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .stdout;
    if upstream.is_empty() {
        return blocked(
            format!(
                "{root} is on {branch}, which tracks nothing — there is no upstream to update from."
            ),
            format!(
                "point it at one:\n  git -C {root} branch --set-upstream-to origin/{branch} {branch}"
            ),
        );
    }

    // The one network call.
    let fetched = git(&root, &["fetch", "--quiet"]);
    if fetched.status != 0 {
        return blocked(
            format!(
                "could not reach the remote for {root}{}",
                git_why(&fetched.stderr)
            ),
            format!("check network access to github.com, then:\n  git -C {root} fetch"),
        );
    }

    // Already contains the upstream tip: up to date, and ALSO the answer when the checkout is ahead.
    if git(&root, &["merge-base", "--is-ancestor", &upstream, "HEAD"]).status == 0 {
        return Check::Current {
            line: format!("Already on {from} — nothing to do."),
            root,
        };
    }
    // Not an ancestor either way = diverged. `--ff-only` would fail with git's own wording; saying it here
    // means the user learns it before anything is attempted.
    if git(&root, &["merge-base", "--is-ancestor", "HEAD", &upstream]).status != 0 {
        return blocked(
            format!("{root} has diverged from {upstream} — it cannot fast-forward."),
            format!(
                "see what is local, then rebase or reset it yourself:\n  git -C {root} log --oneline {upstream}..HEAD"
            ),
        );
    }

    // The version that will actually ship, read from the REMOTE side without checking anything out.
    let remote = git(&root, &["show", &format!("{upstream}:{VERSION_MANIFEST}")]);
    let to = if remote.status == 0 {
        manifest_version(&remote.stdout)
    } else {
        None
    };
    // A pull without a version bump is normal (a fix between releases); "2.1.21 → 2.1.21" reads as a bug.
    let line = match &to {
        Some(to) if *to != from => format!("Update available: {from} → {to}."),
        _ => format!("Newer commits on {upstream} — still {from}."),
    };
    Check::Behind {
        root,
        upstream,
        from,
        to,
        project,
        line,
    }
}

fn print_hint(hint: &str) {
    for line in hint.split('\n') {
        print(&format!("→ {line}"));
    }
}

/// Why [`move_changed_exes_aside`] stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum AsideError {
    /// A program holds an engine (in use, a sharing violation): quitting it (OpenCode) helps.
    InUse(String),
    /// Anything else: no git folder, no upstream to compare with, a copy that failed.
    Other(String),
}

impl std::fmt::Display for AsideError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InUse(why) | Self::Other(why) => f.write_str(why),
        }
    }
}

/// A path git names (always `/`-separated) that is one of the engines: `plugin/bin/<name>.exe`, nothing deeper.
/// A backslash is refused too: a tree made on Unix can name `plugin/bin/..\..\x.exe`, one file there, which
/// Windows reads as a path out of the folder.
fn is_engine(name: &str) -> bool {
    name.strip_prefix("plugin/bin/").is_some_and(|base| {
        !base.contains(['/', '\\'])
            && Path::new(base)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    })
}

/// What a failed move aside of `name` means: `None` to go on without it when the rename cannot cross drives
/// (`ERROR_NOT_SAME_DEVICE`: the git folder, a `.git` file pointing elsewhere or a worktree, is on another one).
/// Git then replaces the file itself, which fails only if something really runs it, as every update did
/// before the move aside existed.
fn aside_failure(name: &str, e: &std::io::Error) -> Option<AsideError> {
    if e.kind() == std::io::ErrorKind::CrossesDevices {
        None
    } else if cfg!(windows) && fsx::is_in_use(e) {
        Some(AsideError::InUse(format!(
            "{name} is in use and could not be moved aside ({e})"
        )))
    } else {
        Some(AsideError::Other(format!(
            "{name} could not be moved aside ({e})"
        )))
    }
}

/// Where [`move_changed_exes_aside`] puts the files it moves: inside the git folder, so they are never
/// untracked files of the checkout (whose next update would refuse it as dirty).
const ASIDE_DIR: &str = "nomo-old";

/// Windows cannot overwrite or delete a running `.exe`, and the checkout's engine runs while it is updated:
/// it IS the updater `nomo setup` starts, and an OpenCode bridge started before Nomo Desktop was installed
/// runs it too. A fast-forward over it fails part way (git asks "Unlink of file failed. Should I try
/// again?"). Windows CAN rename a running file (desktop/install.rs), so each `plugin/bin/*.exe` the move to
/// `target` changes is renamed into `<git dir>/nomo-old/` and a fresh copy of the same bytes put back in its
/// place: the working tree is unchanged, and git then replaces a file nothing runs. Whatever runs keeps its old
/// image. Moved files from earlier updates are deleted first, those still running left for the next one. Only
/// the engines' folder: nothing else of ours is a program that runs.
///
/// # Errors
///
/// What could not be moved, by name ([`AsideError`]). Nothing is half done: a file whose copy could not go
/// back in is renamed back from aside. A file that cannot be moved to another drive is left to git
/// ([`aside_failure`]).
fn move_changed_exes_aside(root: &str, target: &str, git: &Git<'_>) -> Result<(), AsideError> {
    let git_dir = git(root, &["rev-parse", "--absolute-git-dir"]);
    if git_dir.status != 0 || git_dir.stdout.is_empty() {
        return Err(AsideError::Other(format!(
            "could not find its git folder{}",
            git_why(&git_dir.stderr)
        )));
    }
    let aside_dir = Path::new(&git_dir.stdout).join(ASIDE_DIR);
    if let Ok(entries) = std::fs::read_dir(&aside_dir) {
        for entry in entries.flatten() {
            // One still running stays until a later update finds it free.
            let _ = std::fs::remove_file(entry.path());
        }
    }
    // --no-renames: a renamed `.exe` is a deleted one too, which a running image blocks as well. -z: names as
    // they are (no quoting of non-ASCII letters), NUL after each.
    let changed = git(
        root,
        &["diff", "--name-only", "--no-renames", "-z", "HEAD", target],
    );
    if changed.status != 0 {
        return Err(AsideError::Other(format!(
            "could not list what changes{}",
            git_why(&changed.stderr)
        )));
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let rename = |from: &Path, to: &Path| fsx::retry_while_in_use(|| std::fs::rename(from, to));
    let engines = changed.stdout.split('\0').filter(|n| is_engine(n));
    for (n, name) in engines.enumerate() {
        let file = Path::new(root).join(name);
        let Some(base) = file.file_name().map(|b| b.to_string_lossy().into_owned()) else {
            continue;
        };
        if !file.is_file() {
            continue;
        }
        std::fs::create_dir_all(&aside_dir)
            .map_err(|e| AsideError::Other(format!("{}: {e}", aside_dir.display())))?;
        let aside = aside_dir.join(format!("{base}.old-{}-{nanos}-{n}", std::process::id()));
        let mut fresh = file.as_os_str().to_owned();
        fresh.push(".nomo-new");
        let fresh = std::path::PathBuf::from(fresh);
        if let Err(e) = std::fs::copy(&file, &fresh) {
            let _ = std::fs::remove_file(&fresh);
            return Err(AsideError::Other(format!("{name}: {e}")));
        }
        if let Err(e) = rename(&file, &aside) {
            let _ = std::fs::remove_file(&fresh);
            match aside_failure(name, &e) {
                Some(stop) => return Err(stop),
                None => continue,
            }
        }
        if let Err(e) = rename(&fresh, &file) {
            let back = rename(&aside, &file);
            let _ = std::fs::remove_file(&fresh);
            return Err(AsideError::Other(match back {
                Ok(()) => format!("{name}: {e}"),
                Err(again) => format!(
                    "{name} is MISSING ({e}; {again}), restore it: git -C {root} checkout -- {name}"
                ),
            }));
        }
    }
    Ok(())
}

/// [`move_changed_exes_aside`] with the real git, for setup's own pull of `~/.nomo` (`setup/checkout.rs`), which
/// can meet a running checkout engine too (an OpenCode bridge when Nomo Desktop is not installed).
///
/// # Errors
///
/// As [`move_changed_exes_aside`].
pub fn move_running_exes_aside(root: &str, target: &str) -> Result<(), AsideError> {
    move_changed_exes_aside(root, target, &real_git)
}

/// The pulled checkout's engine is the file its `SHA256SUMS` lists (the check `desktop-update` makes before it
/// copies one). This is integrity, not authenticity: `SHA256SUMS` comes from the same commit as the engine, so it
/// catches a pull whose files disagree (a half-built or damaged release), not a hostile remote (which
/// `remote_is_ours` and git's transport answer for).
///
/// No engine passes only for a real checkout from before the Rust engine (2.5.5), whose installer is a script:
/// no `SHA256SUMS`, or one that does not list this engine. An engine the sums list but that is missing or a
/// dangling link fails, so it can never fall through to the unchecked script.
///
/// # Errors
///
/// Why it is not: no readable `SHA256SUMS`, a name it does not list, another hash, a listed engine missing, or
/// (with no engine) a `SHA256SUMS` that exists but cannot be read.
fn shipped_engine(engine: &Path) -> Result<(), String> {
    use crate::desktop::update::{listed, shipped, sums_beside, sums_beside_if_any};
    if !engine.exists() {
        // Fail closed: only no SHA256SUMS at all, or one that does not list the engine, passes; one that cannot
        // be read (a link, too large, an I/O error) is refused like a mismatch.
        return match sums_beside_if_any(engine)? {
            Some(sums) if listed(&sums, ENGINE_FILE).is_some() => {
                Err(format!("{ENGINE_FILE} is missing, but SHA256SUMS lists it"))
            }
            _ => Ok(()),
        };
    }
    let sums = sums_beside(engine)?;
    shipped(&sums, engine).map(drop)
}

/// The pulled engine failed [`shipped_engine`]: nothing of it runs, and the fast-forward is undone back to
/// `head`, the commit the checkout was on before it, so OpenCode keeps loading the version that worked and never
/// starts the unchecked engine either. Says so plainly, with the exact by-hand step when the undo fails.
fn refuse_unshipped(
    root: &str,
    head: &str,
    (to, from): (Option<&str>, &str),
    why: &str,
    git: &Git<'_>,
) {
    print(&format!(
        "Nomo pulled {} but did not run its installer: {why}.",
        to.unwrap_or("the update")
    ));
    let back = git(root, &["reset", "--keep", head]);
    if back.status == 0 {
        print(&format!("{root} is back on {from}, as before the update."));
        print(
            "→ try /nomo-update again later; if this repeats, re-install: bunx nomo-ai --opencode",
        );
    } else {
        print(&format!(
            "Nomo could not put {root} back{}",
            git_why(&back.stderr)
        ));
        print(&format!(
            "→ put it back by hand: git -C {root} reset --keep {head}"
        ));
    }
}

/// `opencodeUpdate`: check, then (only when behind) fast-forward and re-run the installer. 0 for both
/// "updated" and "already current", 1 for anything refused.
fn opencode_update(env: &UpdateEnv<'_>, git: &Git<'_>) -> i32 {
    let (root, upstream, from, to, project, line) = match check_update(env, git) {
        Check::Blocked { line, hint } => {
            print(&format!("Nomo could not update OpenCode: {line}"));
            print_hint(&hint);
            return 1;
        }
        // Up to date costs the reader nothing: no pull, no re-install, no restart advice.
        Check::Current { root, line } => {
            print(&format!("OpenCode plugin: {root}"));
            print(&line);
            return 0;
        }
        Check::Behind {
            root,
            upstream,
            from,
            to,
            project,
            line,
        } => (root, upstream, from, to, project, line),
    };
    print(&format!("OpenCode plugin: {root}"));
    print(&line);
    // Where the checkout is now, by commit: what a refused engine puts it back to ([`refuse_unshipped`]).
    let head = git(&root, &["rev-parse", "HEAD"]).stdout;
    if head.is_empty() || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        print(&format!(
            "Nomo could not read which commit {root} is on, so it changed nothing."
        ));
        print(&format!("→ check it: git -C {root} status"));
        return 1;
    }
    if cfg!(windows)
        && let Err(e) = move_changed_exes_aside(&root, &upstream, git)
    {
        print(&format!("Nomo could not update {root} — {e}"));
        let first = if matches!(e, AsideError::InUse(_)) {
            "quit OpenCode, then "
        } else {
            ""
        };
        print(&format!(
            "→ {first}run it by hand: git -C {root} merge --ff-only {upstream}"
        ));
        return 1;
    }
    // `merge --ff-only`, not `pull --ff-only`: the check already fetched.
    let merged = git(&root, &["merge", "--ff-only", &upstream]);
    if merged.status != 0 {
        print(&format!(
            "Nomo could not fast-forward {root}{}",
            git_why(&merged.stderr)
        ));
        print(&format!(
            "→ run it by hand: git -C {root} merge --ff-only {upstream}"
        ));
        return 1;
    }

    // Re-run the installer ALWAYS: it refreshes the stub and installs any new /nomo-* command the pulled
    // version added, and it is idempotent. The PULLED checkout's own engine runs it (binaries are committed
    // on the branches a checkout follows), so the files match the version just pulled: the engine already
    // running here may predate what the pulled files need. Inherited stdio, so its lines land between ours.
    let plugin = node::join(&root, "plugin");
    let engine = node::join(&plugin, &format!("bin/{ENGINE_FILE}"));
    // Never run a pulled engine the release did not ship: it is checked against the pulled SHA256SUMS first
    // (desktop-update's check), before even `--entries` runs it.
    if let Err(why) = shipped_engine(Path::new(&engine)) {
        refuse_unshipped(&root, &head, (to.as_deref(), &from), &why, git);
        return 1;
    }
    // A checkout pulled to a version before 2.5.8 has no `nomo setup` (and an unknown entry exits 0 in
    // silence): its own opencode-install.sh is then the installer that matches it.
    let mut command = if crate::setup::engine_has_setup(std::path::Path::new(&engine)) {
        let mut c = Command::new(&engine);
        c.args(["setup", "opencode-install"]);
        c
    } else {
        Command::new(node::join(&plugin, "scripts/opencode-install.sh"))
    };
    command.current_dir(if project { env.cwd } else { root.as_str() });
    if project {
        command.arg("--project");
    }
    if !command.status().is_ok_and(|s| s.success()) {
        print(&format!(
            "Nomo pulled {} but the installer failed.",
            to.as_deref().unwrap_or("the update")
        ));
        let flag = if project { " --project" } else { "" };
        print(&format!("→ run it by hand: {}{flag}", installer(&plugin)));
        return 1;
    }

    match to {
        Some(to) if to != from => print(&format!("Updated to {to}.")),
        _ => print("Updated."),
    }
    print(RESTART);
    0
}

/// The entry: argv after the entry name. `--check` prints the usage (and checks nothing); `--dry-run`/`-n`
/// is the read-only half `bin/nomo-ai.mjs` shows in its plan preview; `--global` restricts to global scope.
pub fn main(args: &[String]) -> i32 {
    let has = |flag: &str| args.iter().any(|a| a == flag);
    if has("--check") {
        print(USAGE);
        return 0;
    }
    let stub_paths = opencode_stub_paths(&process_env);
    let cwd = std::env::current_dir()
        .map_or_else(|_| String::new(), |d| d.to_string_lossy().into_owned());
    let plugin_root = crate::cli::plugin_root();
    let env = UpdateEnv {
        stub_paths: &stub_paths,
        cwd: &cwd,
        global: has("--global"),
        plugin_root: &plugin_root,
    };
    if has("--dry-run") || has("-n") {
        return match check_update(&env, &real_git) {
            Check::Blocked { line, hint } => {
                print(&line);
                print_hint(&hint);
                1
            }
            Check::Current { line, .. } | Check::Behind { line, .. } => {
                print(&line);
                0
            }
        };
    }
    opencode_update(&env, &real_git)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::collections::HashMap;

    #[test]
    fn only_a_top_level_engine_is_moved_aside() {
        assert!(is_engine("plugin/bin/nomo-windows-x86_64.exe"));
        assert!(is_engine("plugin/bin/Engine.EXE"));
        assert!(!is_engine("plugin/bin/nomo-darwin"));
        assert!(!is_engine("plugin/tools/other.exe"));
        assert!(!is_engine("plugin/bin/sub/x.exe"));
        assert!(!is_engine("plugin/bin/..\\..\\x.exe"));
        assert!(!is_engine("plugin/bin/"));
    }

    #[test]
    fn a_move_to_another_drive_is_left_to_git_and_only_a_held_file_says_in_use() {
        let cross = std::io::Error::from(std::io::ErrorKind::CrossesDevices);
        assert_eq!(aside_failure("plugin/bin/a.exe", &cross), None);
        let other = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert!(matches!(
            aside_failure("plugin/bin/a.exe", &other),
            Some(AsideError::Other(_))
        ));
        #[cfg(windows)]
        {
            // What Windows itself says: ERROR_NOT_SAME_DEVICE, ERROR_SHARING_VIOLATION.
            assert_eq!(
                aside_failure("a.exe", &std::io::Error::from_raw_os_error(17)),
                None
            );
            assert!(matches!(
                aside_failure("a.exe", &std::io::Error::from_raw_os_error(32)),
                Some(AsideError::InUse(_))
            ));
        }
    }
    #[test]
    fn manifest_version_reads_like_json_parse() {
        assert_eq!(
            manifest_version(r#"{"name":"nomo","version":"2.1.22"}"#).as_deref(),
            Some("2.1.22")
        );
        assert_eq!(
            manifest_version(r#"{"version":"1","version":"2"}"#).as_deref(),
            Some("2")
        );
        for text in [
            r#"{"version":""}"#,
            r#"{"version":3}"#,
            "null",
            r#"["2.1"]"#,
            "nope",
            "",
        ] {
            assert_eq!(manifest_version(text), None, "{text}");
        }
    }

    #[test]
    fn only_an_absolute_plugin_dist_target_is_accepted() {
        let stub =
            |t: &str| format!("// nomo-opencode-install\nexport {{ default }} from \"{t}\";\n");
        assert_eq!(
            accepted_target(&stub("/a/plugin/dist/opencode.js")).as_deref(),
            Some("/a/plugin/dist/opencode.js")
        );
        assert_eq!(accepted_target(&stub("./a/plugin/dist/opencode.js")), None);
        assert_eq!(accepted_target(&stub("/a/other/opencode.js")), None);
        assert_eq!(accepted_target("export default {};\n"), None);
        assert_eq!(
            accepted_target(&stub("//evil.example/a/plugin/dist/opencode.js")).is_some(),
            !cfg!(windows)
        );
    }

    /// A scripted git: answers by the exact argument line, anything else exits 1.
    fn scripted(answers: &[(&str, i32, &str)]) -> impl Fn(&str, &[&str]) -> GitRun {
        let map: HashMap<String, (i32, String)> = answers
            .iter()
            .map(|(k, s, o)| ((*k).to_owned(), (*s, (*o).to_owned())))
            .collect();
        move |_dir, args| {
            let (status, stdout) = map
                .get(&args.join(" "))
                .cloned()
                .unwrap_or((1, String::new()));
            GitRun {
                status,
                stdout,
                stderr: String::new(),
            }
        }
    }

    /// The Windows step's file moves (BS-AG-814 runs them on Windows with the engine running): each changed
    /// `.exe` keeps its bytes in place, its old file goes into the git folder, nothing else is touched, and
    /// the next run deletes what the last one moved.
    #[test]
    fn changed_exes_are_moved_into_the_git_folder_and_their_bytes_put_back() {
        let dir = TestDir::new("ocaside");
        let root = dir.path().join("nomo");
        let bin = root.join("plugin/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(bin.join("nomo-windows-x86_64.exe"), "engine v1").unwrap();
        std::fs::write(bin.join("nomo-darwin"), "mac engine").unwrap();
        let git_dir = root.join(".git").to_string_lossy().into_owned();
        // NUL-separated (-z), a name with non-ASCII letters as git writes it there, and an .exe outside
        // plugin/bin that is never moved.
        let changed = "plugin/bin/nomo-windows-x86_64.exe\0plugin/bin/nomo-darwin\0plugin/bin/gone.EXE\0\
                       plugin/bin/엔진 helper.exe\0plugin/tools/other.exe\0";
        std::fs::write(bin.join("엔진 helper.exe"), "helper v1").unwrap();
        std::fs::create_dir_all(root.join("plugin/tools")).unwrap();
        std::fs::write(root.join("plugin/tools/other.exe"), "not an engine").unwrap();
        let answers = [
            ("rev-parse --absolute-git-dir", 0, git_dir.as_str()),
            (
                "diff --name-only --no-renames -z HEAD origin/main",
                0,
                changed,
            ),
        ];
        let git = scripted(&answers);
        let root_text = root.to_string_lossy().into_owned();
        let aside = root.join(".git").join(ASIDE_DIR);
        let listing = || {
            let mut names: Vec<String> = std::fs::read_dir(&aside)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };

        assert_eq!(
            move_changed_exes_aside(&root_text, "origin/main", &git),
            Ok(())
        );
        let first = listing();
        assert_eq!(first.len(), 2, "{first:?}");
        assert!(
            first[0].starts_with("nomo-windows-x86_64.exe.old-"),
            "{first:?}"
        );
        assert!(first[1].starts_with("엔진 helper.exe.old-"), "{first:?}");
        assert_eq!(
            std::fs::read_to_string(aside.join(&first[0])).unwrap(),
            "engine v1"
        );
        assert_eq!(
            std::fs::read_to_string(bin.join("nomo-windows-x86_64.exe")).unwrap(),
            "engine v1"
        );
        let mut in_bin: Vec<String> = std::fs::read_dir(&bin)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        in_bin.sort();
        assert_eq!(
            in_bin,
            ["nomo-darwin", "nomo-windows-x86_64.exe", "엔진 helper.exe"]
        );
        assert_eq!(
            std::fs::read_to_string(root.join("plugin/tools/other.exe")).unwrap(),
            "not an engine"
        );

        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(
            move_changed_exes_aside(&root_text, "origin/main", &git),
            Ok(())
        );
        let second = listing();
        assert_eq!(second.len(), 2, "{second:?}");
        assert!(
            second.iter().all(|n| !first.contains(n)),
            "the first run's files are pruned"
        );

        let no_git = scripted(&[]);
        assert!(move_changed_exes_aside(&root_text, "origin/main", &no_git).is_err());
    }

    #[cfg(unix)] // POSIX paths throughout; on Windows the real updater runs in BS-AG-814 and BS-AG-816
    #[test]
    fn a_checkout_one_commit_behind_reports_the_remote_version() {
        let dir = TestDir::new("ocupdate");
        let root = dir.path().join("nomo").to_string_lossy().into_owned();
        let target = format!("{root}/plugin/dist/opencode.js");
        std::fs::create_dir_all(format!("{root}/plugin/dist")).unwrap();
        std::fs::create_dir_all(format!("{root}/plugin/.claude-plugin")).unwrap();
        std::fs::write(&target, "").unwrap();
        std::fs::write(
            format!("{root}/{VERSION_MANIFEST}"),
            r#"{"version":"2.1.22"}"#,
        )
        .unwrap();
        let stub = dir.path().join("nomo.js").to_string_lossy().into_owned();
        std::fs::write(&stub, format!("export {{ default }} from \"{target}\";\n")).unwrap();
        let stubs = [stub];
        let env = UpdateEnv {
            stub_paths: &stubs,
            cwd: "/nonexistent",
            global: true,
            plugin_root: "/p",
        };
        let mut answers = vec![
            ("rev-parse --show-toplevel", 0, root.as_str()),
            (
                "remote get-url origin",
                0,
                "https://github.com/KarrixLee/nomo.git",
            ),
            ("symbolic-ref --short -q HEAD", 0, "main"),
            ("status --porcelain", 0, ""),
            (
                "rev-parse --abbrev-ref --symbolic-full-name @{u}",
                0,
                "origin/main",
            ),
            ("fetch --quiet", 0, ""),
            ("merge-base --is-ancestor HEAD origin/main", 0, ""),
            (
                "show origin/main:plugin/.claude-plugin/plugin.json",
                0,
                r#"{"version":"2.1.23"}"#,
            ),
        ];
        let check = check_update(&env, &scripted(&answers));
        assert!(
            matches!(&check, Check::Behind { line, .. } if line == "Update available: 2.1.22 → 2.1.23."),
            "{check:?}"
        );
        answers[2] = ("symbolic-ref --short -q HEAD", 1, "");
        let check = check_update(&env, &scripted(&answers));
        assert!(
            matches!(&check, Check::Blocked { line, .. } if line.ends_with("is detached at ? — pinned by an earlier --ref install, so it is left alone.")),
            "{check:?}"
        );
        let none = UpdateEnv {
            stub_paths: &[],
            ..env
        };
        assert_eq!(
            check_update(&none, &scripted(&[])),
            Check::Blocked {
                line: "OpenCode has no global Nomo plugin stub, so there is nothing to update globally. If you installed Nomo into a project, run /nomo-update inside OpenCode there.".to_owned(),
                hint: format!("install it: /p/bin/{ENGINE_FILE} setup opencode-install"),
            }
        );
    }

    /// The pulled engine is checked against the pulled `SHA256SUMS`: listed with its hash passes, anything else
    /// says why; no engine at all (a checkout from before the Rust engine) passes.
    #[test]
    fn a_pulled_engine_must_be_the_file_sha256sums_lists() {
        let dir = TestDir::new("ocshipped");
        let engine = dir.path().join(ENGINE_FILE);
        assert_eq!(shipped_engine(&engine), Ok(()));
        std::fs::write(&engine, "engine").unwrap();
        assert_eq!(
            shipped_engine(&engine),
            Err("no readable SHA256SUMS".to_owned())
        );
        let sums = dir.path().join("SHA256SUMS");
        std::fs::write(&sums, format!("{}  other\n", "0".repeat(64))).unwrap();
        assert_eq!(
            shipped_engine(&engine),
            Err(format!("SHA256SUMS does not list {ENGINE_FILE}"))
        );
        std::fs::write(&sums, format!("{}  {ENGINE_FILE}\n", "0".repeat(64))).unwrap();
        assert_eq!(
            shipped_engine(&engine),
            Err(format!("{ENGINE_FILE} is not the file SHA256SUMS lists"))
        );
        let hash = crate::crypto::hex(&crate::crypto::kdf::sha256(
            &std::fs::read(&engine).unwrap(),
        ));
        std::fs::write(&sums, format!("{hash}  {ENGINE_FILE}\n")).unwrap();
        assert_eq!(shipped_engine(&engine), Ok(()));
    }

    /// No engine passes only for a real pre-Rust checkout (no SHA256SUMS, or one not listing the engine): an
    /// engine the sums list but that is gone (or a dangling link) never falls through to the unchecked script.
    #[test]
    fn a_missing_engine_passes_only_when_sha256sums_does_not_list_it() {
        let dir = TestDir::new("ocmissing");
        let engine = dir.path().join(ENGINE_FILE);
        let sums = dir.path().join("SHA256SUMS");
        assert_eq!(shipped_engine(&engine), Ok(()), "no engine, no sums");
        std::fs::write(&sums, format!("{}  other\n", "0".repeat(64))).unwrap();
        assert_eq!(shipped_engine(&engine), Ok(()), "sums without this engine");
        std::fs::write(&sums, format!("{}  {ENGINE_FILE}\n", "0".repeat(64))).unwrap();
        let missing = Err(format!("{ENGINE_FILE} is missing, but SHA256SUMS lists it"));
        assert_eq!(shipped_engine(&engine), missing);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("gone"), &engine).unwrap();
            assert_eq!(shipped_engine(&engine), missing, "a dangling link");
            std::fs::remove_file(&engine).unwrap();
        }
        // Fail closed: a SHA256SUMS that exists but cannot be read is not "none".
        let unreadable = Err("no readable SHA256SUMS".to_owned());
        std::fs::write(&sums, vec![b'0'; 8192]).unwrap();
        assert_eq!(shipped_engine(&engine), unreadable, "too large");
        std::fs::remove_file(&sums).unwrap();
        std::fs::create_dir(&sums).unwrap();
        assert_eq!(
            shipped_engine(&engine),
            unreadable,
            "a folder (an I/O error)"
        );
    }

    /// The git a real update of `root` (one commit behind `origin/main`, at commit `0123abcd`) asks, answered.
    #[cfg(unix)]
    fn behind_script(root: &str) -> [(&str, i32, &str); 11] {
        [
            ("rev-parse --show-toplevel", 0, root),
            (
                "remote get-url origin",
                0,
                "https://github.com/KarrixLee/nomo.git",
            ),
            ("symbolic-ref --short -q HEAD", 0, "main"),
            ("status --porcelain", 0, ""),
            (
                "rev-parse --abbrev-ref --symbolic-full-name @{u}",
                0,
                "origin/main",
            ),
            ("fetch --quiet", 0, ""),
            ("merge-base --is-ancestor HEAD origin/main", 0, ""),
            (
                "show origin/main:plugin/.claude-plugin/plugin.json",
                0,
                r#"{"version":"2.1.23"}"#,
            ),
            ("rev-parse HEAD", 0, "0123abcd"),
            ("merge --ff-only origin/main", 0, ""),
            ("reset --keep 0123abcd", 0, ""),
        ]
    }

    /// An update whose pulled engine is not what its `SHA256SUMS` lists never runs it (not even `--entries`),
    /// undoes the fast-forward and fails.
    #[cfg(unix)] // a shell-script engine; the check itself is the platform-neutral case above
    #[test]
    fn a_pulled_engine_that_fails_its_checksum_is_never_run() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = TestDir::new("ocmismatch");
        let root = dir.path().join("nomo").to_string_lossy().into_owned();
        let target = format!("{root}/plugin/dist/opencode.js");
        std::fs::create_dir_all(format!("{root}/plugin/dist")).unwrap();
        std::fs::create_dir_all(format!("{root}/plugin/.claude-plugin")).unwrap();
        std::fs::create_dir_all(format!("{root}/plugin/bin")).unwrap();
        std::fs::write(&target, "").unwrap();
        std::fs::write(
            format!("{root}/{VERSION_MANIFEST}"),
            r#"{"version":"2.1.22"}"#,
        )
        .unwrap();
        let ran = dir.path().join("ran");
        let engine = format!("{root}/plugin/bin/{ENGINE_FILE}");
        std::fs::write(
            &engine,
            format!("#!/bin/sh\necho \"$*\" >> '{}'\n", ran.display()),
        )
        .unwrap();
        std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            format!("{root}/plugin/bin/SHA256SUMS"),
            format!("{}  {ENGINE_FILE}\n", "0".repeat(64)),
        )
        .unwrap();
        let stub = dir.path().join("nomo.js").to_string_lossy().into_owned();
        std::fs::write(&stub, format!("export {{ default }} from \"{target}\";\n")).unwrap();
        let stubs = [stub];
        let env = UpdateEnv {
            stub_paths: &stubs,
            cwd: "/nonexistent",
            global: true,
            plugin_root: "/p",
        };
        let script = behind_script(&root);
        let answers = scripted(&script);
        let calls = std::cell::RefCell::new(Vec::new());
        let git = |dir: &str, args: &[&str]| {
            calls.borrow_mut().push(args.join(" "));
            answers(dir, args)
        };
        assert_eq!(opencode_update(&env, &git), 1);
        assert!(!ran.exists(), "the unchecked engine ran");
        {
            let calls = calls.borrow();
            assert_eq!(
                calls
                    .iter()
                    .rev()
                    .take(2)
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                ["reset --keep 0123abcd", "merge --ff-only origin/main"],
                "the fast-forward is undone: {calls:?}"
            );
        }

        // The same checkout with the right hash: the installer runs (proof the stand-in would have shown it).
        let hash = crate::crypto::hex(&crate::crypto::kdf::sha256(
            &std::fs::read(&engine).unwrap(),
        ));
        std::fs::write(
            format!("{root}/plugin/bin/SHA256SUMS"),
            format!("{hash}  {ENGINE_FILE}\n"),
        )
        .unwrap();
        opencode_update(&env, &git);
        assert!(ran.exists(), "the checked engine never ran");

        // A listed engine that is missing never falls through to the unchecked script installer.
        std::fs::remove_file(&ran).unwrap();
        std::fs::remove_file(&engine).unwrap();
        std::fs::create_dir_all(format!("{root}/plugin/scripts")).unwrap();
        let script = format!("{root}/plugin/scripts/opencode-install.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho sh >> '{}'\n", ran.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        calls.borrow_mut().clear();
        assert_eq!(opencode_update(&env, &git), 1);
        assert!(!ran.exists(), "the unchecked script ran");
        assert_eq!(
            calls.borrow().last().map(String::as_str),
            Some("reset --keep 0123abcd")
        );
    }
}
