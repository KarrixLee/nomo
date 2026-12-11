//! `~/.nomo`: the plugin folder the checkout agents (OpenCode, Cursor, Antigravity, Devin) point their hooks
//! at. It must outlive this process (an `npx` cache does not) and must never be a host's version-pinned plugin
//! cache (deleted on upgrade), so it is a folder we own that never moves.
//!
//! Two ways to hold it:
//! - a git checkout of KarrixLee/nomo (`npx nomo-ai`, developers, `--ref`): cloned, pulled, pinned;
//! - the Nomo app's own copy (`--from <the app's plugin folder>`, NOM-340; on Windows `--from-engine`, the copy
//!   built into the engine, NOM-378): download users may have no git, and a git command on a fresh Mac opens the
//!   Xcode tools prompt. The app runs `nomo setup --from …` on first launch and after each update; an existing
//!   git checkout of ours is moved to `~/.nomo.git-backup-<time>` ONCE (one-way, not kept as a second path). An
//!   app-held `~/.nomo` is left alone by a plain run and refused to `--ref`.

use std::fs;
use std::path::Path;

use super::agents::Failure;
use super::ctx::{APP_MARK, AppCopy, CLONE_URL, Checkout, Ctx, REPO, RunOpts, engine_name};
use crate::base::paths::remote_is_ours;

impl Ctx {
    /// Clone `~/.nomo`, bring it up to date (or onto `--ref`), or fill it from the app. Shared by the checkout
    /// agents, so selecting several pulls once and the rest are no-ops.
    ///
    /// # Errors
    ///
    /// What stopped it (not ours, detached, no git, a failed command), and what to do by hand.
    pub fn ensure_checkout(&self, label: &str, leg: &str) -> Result<(), Failure> {
        // The app's launch run and its after-update run can overlap: one `~/.nomo` changer at a time, and what
        // `~/.nomo` IS (checkout_kind) is read under the lock.
        let _lock = self.setup_lock(LOCK_WAIT)?;
        if let Some(from) = &self.from {
            if self.filled.get() {
                return Ok(());
            }
            self.copy_from_app(from)?;
            self.filled.set(true);
            return Ok(());
        }
        let co = &self.checkout;
        let own = format!(
            "<checkout>/plugin/bin/{} setup {leg}",
            engine_name().unwrap_or("nomo")
        );
        match self.checkout_kind() {
            Checkout::App => {
                if self.git_ref.is_some() {
                    return Err(Failure::new(
                        format!("{co} is kept by the Nomo app, so --ref cannot pin it"),
                        format!(
                            "Install from a checkout of your own instead:\n    git clone {CLONE_URL} <checkout> && {own}"
                        ),
                    ));
                }
                self.say(&format!(
                    "  {}",
                    self.dim(&format!("{co} is kept by the Nomo app — using it as is"))
                ));
                Ok(())
            }
            // Before anything else that is not the app's copy, as the JS installer did: no git, no checkout.
            _ if !Self::has_program("git") => Err(Failure::new(
                "`git` is not on PATH",
                format!("{label} installs from a checkout; install git and re-run."),
            )),
            Checkout::Other => Err(Failure::new(
                format!("{co} exists but is not a git checkout"),
                format!(
                    "Move it aside and re-run, or run the installer from a checkout you already have:\n    {own}"
                ),
            )),
            Checkout::Git => self.update_git(&own),
            Checkout::Missing => self.clone_fresh(),
        }
    }

    fn update_git(&self, own: &str) -> Result<(), Failure> {
        let co = &self.checkout;
        // Somebody else's ~/.nomo would get a `git pull` aimed at it. Prove it is ours first.
        let remote = self.git(&["remote", "get-url", "origin"]);
        if !remote_is_ours(remote.trim()) {
            let shown = if remote.is_empty() {
                "?"
            } else {
                remote.as_str()
            };
            return Err(Failure::new(
                format!("{co} is a git checkout of something else (origin: {shown})"),
                format!(
                    "Move it aside, then re-run. Or install from a checkout you already have:\n    {own}"
                ),
            ));
        }
        // A branch checkout fast-forwards; a --ref checkout is deliberately DETACHED and cannot.
        let branch = self.git(&["symbolic-ref", "--short", "-q", "HEAD"]);
        let at: std::borrow::Cow<'_, str> = if branch.is_empty() {
            let described = self.git(&["describe", "--tags", "--always"]);
            std::borrow::Cow::Owned(format!(
                "detached at {}",
                if described.is_empty() {
                    "?"
                } else {
                    described.as_str()
                }
            ))
        } else {
            std::borrow::Cow::Borrowed(branch.as_str())
        };
        let git = |args: &[&str]| {
            let mut all = vec!["-C".to_owned(), co.clone()];
            all.extend(args.iter().map(|a| (*a).to_owned()));
            self.run("git", &all, RunOpts::default())
        };
        if let Some(r) = &self.git_ref {
            // One path for a branch AND a tag: fetch exactly that ref, detach onto it (idempotent).
            self.say(&format!(
                "  {}",
                self.dim(&format!("{co} already exists ({at}) — pinning to {r}"))
            ));
            if let Some(error) = git(&["fetch", "--depth", "1", "origin", r])
                .or_else(|| self.engines_aside("FETCH_HEAD"))
                .or_else(|| git(&["checkout", "--detach", "FETCH_HEAD"]))
            {
                return Err(Failure::new(
                    error,
                    format!(
                        "Does `{r}` exist in {REPO}? Otherwise it is local changes in {co} —\ncheck `git -C {co} status`, or move it aside and re-run."
                    ),
                ));
            }
        } else if branch.is_empty() {
            // Refusing beats silently fast-forwarding a pin back onto the default branch.
            return Err(Failure::new(
                format!("{co} is {at} — pinned by an earlier --ref run"),
                format!(
                    "`git pull --ff-only` cannot update a detached HEAD. Re-run with --ref <branch-or-tag>\nto move the pin, or go back to the default branch with `git -C {co} checkout main`, then re-run."
                ),
            ));
        } else {
            self.say(&format!(
                "  {}",
                self.dim(&format!("{co} already exists ({at}) — updating"))
            ));
            // Windows: fetch, the engines moved aside, then the same fast-forward `pull --ff-only` makes.
            let pulled = if cfg!(windows) {
                git(&["fetch"])
                    .or_else(|| self.engines_aside("@{upstream}"))
                    .or_else(|| git(&["merge", "--ff-only", "@{upstream}"]))
            } else {
                git(&["pull", "--ff-only"])
            };
            if let Some(error) = pulled {
                return Err(Failure::new(
                    error,
                    format!(
                        "Local commits or a dirty tree in {co}? Sort it out there, then re-run."
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Windows, before git moves `~/.nomo` to `target`: every `plugin/bin/*.exe` that changes moved out of the way
    /// (`opencode_update`'s move-aside), as the OpenCode updater does. With no Nomo Desktop installed, an OpenCode
    /// bridge runs the checkout's own engine, and Windows cannot overwrite a running `.exe`. `None` when done, off
    /// Windows and in a dry run; else what to tell the user.
    fn engines_aside(&self, target: &str) -> Option<String> {
        if !cfg!(windows) || self.dry {
            return None;
        }
        crate::commands::opencode_update::move_running_exes_aside(&self.checkout, target)
            .err()
            .map(|e| match e {
                crate::commands::opencode_update::AsideError::InUse(why) => {
                    format!("{why}; quit OpenCode (its Nomo bridge runs that engine), then re-run")
                }
                crate::commands::opencode_update::AsideError::Other(why) => why,
            })
    }

    fn clone_fresh(&self) -> Result<(), Failure> {
        let co = &self.checkout;
        // `--branch` takes a tag as happily as a branch. The detach afterwards is load-bearing: DETACHED IS HOW A
        // PIN IS RECOGNISED on a later run (a branch clone stays attached and would be fast-forwarded later).
        let mut args = vec!["clone".to_owned(), "--depth".to_owned(), "1".to_owned()];
        if let Some(r) = &self.git_ref {
            args.push("--branch".to_owned());
            args.push(r.clone());
        }
        args.push(CLONE_URL.to_owned());
        args.push(co.clone());
        let fail = self.run("git", &args, RunOpts::default()).or_else(|| {
            self.git_ref.as_ref().and_then(|_| {
                self.run(
                    "git",
                    &[
                        "-C".to_owned(),
                        co.clone(),
                        "checkout".to_owned(),
                        "--detach".to_owned(),
                        "HEAD".to_owned(),
                    ],
                    RunOpts::default(),
                )
            })
        });
        match fail {
            Some(error) => Err(Failure::new(
                error,
                self.git_ref.as_ref().map_or_else(
                    || "Check network access to github.com and re-run.".to_owned(),
                    |r| {
                        format!(
                            "Check network access to github.com, and that `{r}` exists in {REPO}."
                        )
                    },
                ),
            )),
            None => Ok(()),
        }
    }

    /// Fill `~/.nomo` from the app's plugin copy `from` (a folder, or the one built into this engine): built
    /// beside it, then EXCHANGED with the old one in one atomic rename, so `~/.nomo/plugin/…` (every hook line)
    /// exists at every instant, even if this run is killed. A git checkout it replaces is never deleted: it is
    /// moved to `~/.nomo.git-backup-<time>` (a checkout can hold local work, and the owner's own is one). No git
    /// is run.
    fn copy_from_app(&self, from: &AppCopy) -> Result<(), Failure> {
        let co = &self.checkout;
        // First: a swap killed between its renames left no `~/.nomo`, and what it was must be back before
        // fillable reads what `~/.nomo` is.
        if !self.dry {
            self.finish_interrupted();
        }
        let kind = self.fillable(from)?;
        if self.dry {
            self.say(&format!(
                "  {} copy {from} to {}",
                self.dim("would run:"),
                self.plugin()
            ));
            if kind == Checkout::Git {
                self.say(&format!(
                    "  {} move the git checkout {co} to {}",
                    self.dim("would run:"),
                    backup_name(co)
                ));
            }
            return Ok(());
        }
        let tmp = format!("{co}.{}.tmp", std::process::id());
        // `create_dir`, never `create_dir_all`: a leftover under this name (one finish_interrupted could not
        // clear) is refused, never merged into.
        let plugin = format!("{tmp}/plugin");
        let built = fs::create_dir(&tmp)
            .and_then(|()| match from {
                AppCopy::Dir(dir) => super::copy_tree(Path::new(dir), Path::new(&plugin)),
                AppCopy::Engine => super::engine_copy::write(Path::new(&plugin)),
            })
            .and_then(|()| add_running_engine(from, &plugin))
            .and_then(|()| fs::write(format!("{tmp}/{APP_MARK}"), app_mark_text(from)));
        if let Err(e) = built {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(Failure::new(
                    format!("{tmp} already exists, left by an earlier run"),
                    format!(
                        "{co} was not changed. Move {tmp} aside (it may hold work), then open the Nomo app again."
                    ),
                ));
            }
            let left = fs::remove_dir_all(&tmp)
                .err()
                .map_or_else(String::new, |r| {
                    format!(" (and {tmp} could not be removed: {r})")
                });
            return Err(Failure::new(
                format!("could not copy {from} to {tmp}: {e}{left}"),
                format!(
                    "{co} was not changed. Check free disk space, then open the Nomo app again."
                ),
            ));
        }
        // Ctrl-C between the swap and the backup move would strand the old checkout under a temporary name: it
        // is acted on (exit 130) once the swap and the move are done.
        let defer = self.sigint.defer();
        let old = match self.swap_in(kind, tmp) {
            Ok(old) => old,
            Err(f) => {
                // The guard exits once dropped if Ctrl-C came: where the old folder is must be said first.
                if self.sigint.seen() {
                    self.err(&format!("  {}\n  {}", f.error, f.hint));
                }
                return Err(f);
            }
        };
        let what = match kind {
            Checkout::Git => {
                let backup = backup_name(co);
                match fs::rename(&old, &backup) {
                    Ok(()) => format!(
                        "replaced the git checkout in {co} with the Nomo app's copy; the checkout is kept in {backup}"
                    ),
                    Err(e) => format!(
                        "replaced the git checkout in {co} with the Nomo app's copy; the checkout is kept in {old} (it could not be renamed to {backup}: {e})"
                    ),
                }
            }
            Checkout::App => match fs::remove_dir_all(&old) {
                Ok(()) => format!("refreshed {co} from the Nomo app"),
                Err(e) => format!(
                    "refreshed {co} from the Nomo app (the previous copy, {old}, could not be removed: {e})"
                ),
            },
            Checkout::Missing | Checkout::Other => {
                format!("copied the Nomo app's plugin into {co}")
            }
        };
        self.say(&format!("  {}", self.dim(&what)));
        drop(defer);
        Ok(())
    }

    /// Put the copy built in `tmp` in place of `~/.nomo` (`kind`), and say where what `~/.nomo` was now is.
    fn swap_in(&self, kind: Checkout, tmp: String) -> Result<String, Failure> {
        let co = &self.checkout;
        let swapped = if kind == Checkout::Missing {
            fs::rename(&tmp, co)
                .map(|()| super::Swapped::Done)
                .map_err(super::SwapFailed::Unchanged)
        } else {
            super::exchange(&tmp, co)
        };
        // Where what `~/.nomo` was now is.
        Ok(match swapped {
            Ok(super::Swapped::Done) => tmp,
            Ok(super::Swapped::OldAt(at)) => {
                if let Err(e) = super::remove_tree(&tmp) {
                    self.say(&format!(
                        "  {}",
                        self.dim(&format!("could not remove {tmp}: {e}"))
                    ));
                }
                at
            }
            Err(super::SwapFailed::Unchanged(e)) => {
                let left = fs::remove_dir_all(&tmp)
                    .err()
                    .map_or_else(String::new, |r| {
                        format!(" ({tmp} could not be removed: {r})")
                    });
                return Err(Failure::new(
                    format!("could not replace {co}: {e}{left}"),
                    format!(
                        "{co} was not changed. Check that the folder is yours, then open the Nomo app again."
                    ),
                ));
            }
            Err(super::SwapFailed::Stranded { old, error }) => {
                return Err(Failure::new(
                    format!("could not replace {co}: {error}"),
                    format!(
                        "{co} is missing now: what it held is in {old}, the Nomo app's copy in {tmp}.\nRe-run (it puts {old} back first), or rename {old} to {co} yourself."
                    ),
                ));
            }
        })
    }

    /// What `~/.nomo` is, if the app's copy at `from` may replace it.
    fn fillable(&self, from: &AppCopy) -> Result<Checkout, Failure> {
        let co = &self.checkout;
        // No bin/ is fine: the apps ship their plugin copy without it (add_running_engine).
        let whole = match from {
            AppCopy::Dir(dir) => {
                Path::new(&format!("{dir}/{}", super::engine_copy::MARK_FILE)).is_file()
            }
            AppCopy::Engine => super::engine_copy::carried(),
        };
        if !whole {
            return Err(match from {
                AppCopy::Dir(_) => Failure::new(
                    format!("{from} does not look like a Nomo plugin folder (no scripts/run.sh)"),
                    "Reinstall the Nomo app, then open it again.",
                ),
                AppCopy::Engine => Failure::new(
                    "this engine carries no plugin copy (only the Windows engine does)",
                    "Use --from <plugin folder> instead.",
                ),
            });
        }
        // A link would be swapped away as a link (its target left alone), and the folder it named would stop
        // being the one the hooks use: someone set that up on purpose, so it is theirs to move.
        if fs::symlink_metadata(co).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(Failure::new(
                format!("{co} is a symbolic link, so the Nomo app will not replace it"),
                "Move the link aside (the folder it points to is not touched), then open the Nomo app again.",
            ));
        }
        let kind = self.checkout_kind();
        match kind {
            Checkout::Other => {
                return Err(Failure::new(
                    format!(
                        "{co} exists but is neither a git checkout of Nomo nor the Nomo app's copy"
                    ),
                    format!(
                        "Move it aside, then open the Nomo app again (or re-run with --from {from})."
                    ),
                ));
            }
            Checkout::Git if !git_origin_is_ours(co) => {
                return Err(Failure::new(
                    format!("{co} is a git checkout of something else"),
                    "Move it aside, then open the Nomo app again.",
                ));
            }
            _ => {}
        }
        Ok(kind)
    }

    /// What a killed `--from` left beside `~/.nomo`, from a process that is gone (this one included: under the
    /// setup lock nothing of ours exists yet, so a folder under our own pid is a dead run's that had it first):
    /// - `~/.nomo.<pid>.swap`, the two-rename swap's parking name: what `~/.nomo` was. With `~/.nomo` missing
    ///   (killed between the renames) it is put back; otherwise it is handled like a `.tmp`.
    /// - `~/.nomo.<pid>.tmp`: a git checkout there is a replaced one the run did not get to rename, so it is
    ///   renamed to a backup now; anything else is a half-built or previous app copy, and goes.
    fn finish_interrupted(&self) {
        let co = &self.checkout;
        for (swap, path) in super::leftovers(co) {
            let note = if swap && fs::symlink_metadata(co).is_err() {
                match fs::rename(&path, co) {
                    Ok(()) => format!(
                        "an earlier run was interrupted with {co} moved aside: put {path} back"
                    ),
                    Err(e) => format!(
                        "an earlier run was interrupted with {co} moved aside; it is in {path} (could not put it back: {e})"
                    ),
                }
            } else if Path::new(&format!("{path}/.git")).exists() {
                let backup = backup_name(co);
                match fs::rename(&path, &backup) {
                    Ok(()) => format!(
                        "an earlier run was interrupted: its git checkout {path} is now {backup}"
                    ),
                    Err(e) => format!(
                        "an earlier run was interrupted and left the git checkout {path} (could not rename it to {backup}: {e})"
                    ),
                }
            } else {
                match fs::remove_dir_all(&path) {
                    Ok(()) => format!("removed {path}, left by an interrupted run"),
                    Err(e) => format!("could not remove {path}, left by an interrupted run: {e}"),
                }
            };
            self.say(&format!("  {}", self.dim(&note)));
        }
    }

    /// The setup lock (`<state folder>/setup.lock`, a blocking OS file lock, released when the file closes,
    /// even on a kill): a second run waits for the first, with no timer.
    pub(super) fn setup_lock(
        &self,
        wait: std::time::Duration,
    ) -> Result<Option<fs::File>, Failure> {
        if self.dry {
            return Ok(None);
        }
        if self.lock_lost.get() {
            return Err(lock_timed_out(wait));
        }
        let got = self.acquire_lock(&self.cc_dir(), wait);
        if got.is_err() {
            self.lock_lost.set(true);
        }
        got.map(Some)
    }

    /// `<dir>/setup.lock`, locked within `wait` (see [`Self::setup_lock`]).
    fn acquire_lock(&self, dir: &str, wait: std::time::Duration) -> Result<fs::File, Failure> {
        let path = format!("{dir}/setup.lock");
        let opened = crate::base::fsx::create_private_dir_all(Path::new(dir)).and_then(|()| {
            let mut options = fs::OpenOptions::new();
            options.create(true).truncate(false).write(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            options.open(&path)
        });
        let file = opened.map_err(|e| {
            Failure::new(
                format!("could not open {path}: {e}"),
                format!("Check that {dir} is yours, then re-run."),
            )
        })?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                self.say(&format!(
                    "  {}",
                    self.dim("another nomo setup is running — waiting for it to finish")
                ));
                // The other run may sit at a git prompt (an ssh passphrase, a host key) forever: the blocking
                // lock waits on a helper thread, this one at most `wait`. If the wait runs out, the thread is
                // left blocked; should it get the lock later, its send fails, the file drops and the lock goes.
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let locked = file.lock().map(|()| file);
                    let _ = tx.send(locked);
                });
                match rx.recv_timeout(wait) {
                    Ok(Ok(file)) => Ok(file),
                    Ok(Err(e)) => Err(lock_failed(&path, &e)),
                    Err(_) => Err(lock_timed_out(wait)),
                }
            }
            Err(fs::TryLockError::Error(e)) => Err(lock_failed(&path, &e)),
        }
    }
}

/// How long a setup run waits for another one's hold on `~/.nomo` (a clone or pull, or the app's copy) or on
/// the Windows install folder.
pub(super) const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

fn lock_timed_out(wait: std::time::Duration) -> Failure {
    Failure::new(
        format!(
            "another nomo setup was still running after {} s (it may be waiting at a git or ssh prompt in a terminal)",
            wait.as_secs()
        ),
        format!(
            "Finish or stop the other run (a terminal running `nomo setup` or `{}`), then try again.",
            crate::commands::NOMO_AI
        ),
    )
}

fn lock_failed(path: &str, e: &std::io::Error) -> Failure {
    Failure::new(
        format!("could not lock {path}: {e}"),
        "Re-run; if it keeps failing, check the folder's file system.",
    )
}

/// `~/.nomo.git-backup-<UTC yyyymmdd-hhmmss>`, with `-<n>` when that exists already.
/// The apps' plugin copies have no bin/ (NOM-341: the Mac app's `Contents/Resources/plugin`; the copy built into
/// the Windows engine, NOM-378), so as not to carry every platform's engine twice: the engine for this computer is
/// the one running this setup, which the app keeps beside Nomo Desktop. It goes into the copy's `bin/` under the
/// name the hooks run. A folder that has its own engine keeps it.
fn add_running_engine(from: &AppCopy, plugin: &str) -> std::io::Result<()> {
    let Some(name) = engine_name() else {
        return Ok(());
    };
    if let AppCopy::Dir(dir) = from
        && Path::new(&format!("{dir}/bin/{name}")).is_file()
    {
        return Ok(());
    }
    let bin = Path::new(plugin).join("bin");
    crate::base::fsx::create_private_dir_all(&bin)?;
    let dest = bin.join(name);
    // Whatever the copied folder left at that name (a dangling link above all) goes first: `fs::copy` would
    // write through a link to wherever it points.
    match fs::symlink_metadata(&dest) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(&dest)?,
        Ok(_) => fs::remove_file(&dest)?,
        Err(_) => {}
    }
    fs::copy(std::env::current_exe()?, &dest).map(drop)
}

fn backup_name(co: &str) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let base = format!("{co}.git-backup-{}", utc_stamp(secs));
    let free = |p: &str| fs::symlink_metadata(p).is_err();
    if free(&base) {
        return base;
    }
    (2..=999)
        .map(|n| format!("{base}-{n}"))
        .find(|p| free(p))
        .unwrap_or_else(|| format!("{base}-{}", std::process::id()))
}

/// `yyyymmdd-hhmmss` for a Unix time (UTC; Howard Hinnant's days-from-civil, inverted).
fn utc_stamp(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The marker's text: where the copy came from and its version (for a person reading the folder).
fn app_mark_text(from: &AppCopy) -> String {
    match from {
        AppCopy::Dir(dir) => format!(
            "Kept by the Nomo app (nomo setup --from). Copied from {dir}, version {}.\n",
            super::commands::plugin_version(dir)
        ),
        AppCopy::Engine => format!(
            "Kept by the Nomo app (nomo setup --from-engine). Copied from {from}, version {}.\n",
            crate::base::version::PLUGIN_VERSION
        ),
    }
}

/// Is `<co>/.git/config`'s `[remote "origin"]` url ours? Read as text: running git here could open the Xcode
/// tools prompt on a Mac without them.
fn git_origin_is_ours(co: &str) -> bool {
    let Some(text) = super::read_text(&format!("{co}/.git/config")) else {
        return false;
    };
    let mut in_origin = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_origin = line == "[remote \"origin\"]";
            continue;
        }
        if in_origin
            && let Some(rest) = line.strip_prefix("url")
            && let Some(url) = rest.trim_start().strip_prefix('=')
        {
            return remote_is_ours(url.trim());
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    /// A Ctx whose home is `home` (nothing of the real one is read or written).
    fn ctx_at(home: &str) -> Ctx {
        let mut ctx = Ctx::new(crate::setup::out::Out::new(true));
        home.clone_into(&mut ctx.home);
        ctx.checkout = format!("{home}/.nomo");
        ctx
    }

    fn names(home: &str) -> Vec<String> {
        crate::setup::dir_names(home)
    }

    /// A reused pid: what a dead run left under THIS run's pid is finished like any other leftover (a git
    /// checkout becomes a backup, whole), never skipped and then merged into.
    #[test]
    fn a_leftover_under_this_runs_own_pid_is_finished_not_merged_into() {
        let dir = TestDir::new("own-pid-leftover");
        let home = dir.path().to_string_lossy().into_owned();
        let mine = format!("{home}/.nomo.{}.tmp", std::process::id());
        assert!(fs::create_dir_all(format!("{mine}/.git")).is_ok());
        assert!(fs::create_dir_all(format!("{mine}/plugin")).is_ok());
        assert!(fs::write(format!("{mine}/plugin/WIP.md"), "uncommitted").is_ok());
        ctx_at(&home).finish_interrupted();
        let all = names(&home);
        let backups: Vec<&String> = all
            .iter()
            .filter(|n| n.starts_with(".nomo.git-backup-"))
            .collect();
        assert_eq!(backups.len(), 1, "{all:?}");
        assert!(!Path::new(&mine).exists(), "{all:?}");
        let kept = backups.first().map(|b| format!("{home}/{b}/plugin/WIP.md"));
        assert_eq!(
            kept.and_then(|p| fs::read_to_string(p).ok()).as_deref(),
            Some("uncommitted")
        );
    }

    /// The two-rename swap killed between its renames: `~/.nomo` is missing and its content sits at
    /// `~/.nomo.<pid>.swap`. The next run puts it back (before it drops the half-built `.tmp`).
    #[test]
    fn a_swap_killed_half_way_is_put_back() {
        let dir = TestDir::new("swap-put-back");
        let home = dir.path().to_string_lossy().into_owned();
        // pid 999999 is past every kernel's default pid range: no such process.
        assert!(fs::create_dir_all(format!("{home}/.nomo.999999.swap/plugin")).is_ok());
        assert!(fs::write(format!("{home}/.nomo.999999.swap/.nomo-app"), "old").is_ok());
        assert!(fs::create_dir_all(format!("{home}/.nomo.999999.tmp/plugin")).is_ok());
        ctx_at(&home).finish_interrupted();
        assert_eq!(names(&home), vec![".nomo".to_owned()]);
        assert_eq!(
            fs::read_to_string(format!("{home}/.nomo/.nomo-app"))
                .ok()
                .as_deref(),
            Some("old")
        );
    }

    /// A run that cannot get the lock within its wait (the other one sits at a git prompt) fails with a
    /// plain reason, never hangs.
    #[test]
    fn a_setup_run_gives_up_waiting_for_the_lock() {
        use std::time::Duration;
        let dir = TestDir::new("setup-lock-timeout");
        let state = dir.path().to_string_lossy().into_owned();
        let Ok(_first) = ctx_at(&state).acquire_lock(&state, Duration::from_secs(10)) else {
            panic!("the first run takes the lock");
        };
        match ctx_at(&state).acquire_lock(&state, Duration::from_millis(300)) {
            Err(f) => assert!(
                f.error
                    .contains("another nomo setup was still running after 0 s"),
                "{}",
                f.error
            ),
            Ok(_) => panic!("the second run must not get the lock the first holds"),
        }
    }

    /// A swap killed between its renames left no `~/.nomo` and the git checkout at `~/.nomo.<pid>.swap`: the
    /// next `--from` puts it back BEFORE deciding what `~/.nomo` is, so it is backed up and replaced in one
    /// run (not refused once with "could not replace").
    #[test]
    fn a_from_run_after_a_half_swap_backs_up_the_checkout_first_time() {
        let dir = TestDir::new("from-after-half-swap");
        let home = dir.path().to_string_lossy().into_owned();
        let app = format!("{home}/App/plugin");
        let engine = engine_name().unwrap_or("nomo");
        for (file, text) in [
            (format!("{app}/bin/{engine}"), "engine"),
            (format!("{app}/scripts/run.sh"), "#!/bin/sh\n"),
            (
                format!("{app}/.claude-plugin/plugin.json"),
                "{\"version\":\"9.9.9\"}",
            ),
            (
                format!("{home}/.nomo.999999.swap/.git/config"),
                "[remote \"origin\"]\n\turl = https://github.com/KarrixLee/nomo.git\n",
            ),
            (format!("{home}/.nomo.999999.swap/plugin/WIP.md"), "mine"),
        ] {
            if let Some(parent) = Path::new(&file).parent() {
                assert!(fs::create_dir_all(parent).is_ok());
            }
            assert!(fs::write(&file, text).is_ok());
        }
        let ctx = ctx_at(&home);
        let done = ctx.copy_from_app(&AppCopy::Dir(app));
        assert!(done.is_ok(), "{:?}", done.err().map(|f| f.error));
        assert!(Path::new(&format!("{home}/.nomo/{APP_MARK}")).exists());
        let all = names(&home);
        let backup = all.iter().find(|n| n.starts_with(".nomo.git-backup-"));
        assert_eq!(
            backup
                .and_then(|b| fs::read_to_string(format!("{home}/{b}/plugin/WIP.md")).ok())
                .as_deref(),
            Some("mine"),
            "{all:?}"
        );
    }

    /// An app-held `~/.nomo` of an older version, as a Windows refresh after a self-update finds it (NOM-378).
    fn old_app_copy(home: &str) -> String {
        let engine = engine_name().unwrap_or("nomo");
        for (file, text) in [
            (format!("{home}/.nomo/{APP_MARK}"), "old"),
            (format!("{home}/.nomo/plugin/bin/{engine}"), "old engine"),
            (format!("{home}/.nomo/plugin/dist/gone-in-new.mjs"), "old"),
            (
                format!("{home}/.nomo/plugin/.claude-plugin/plugin.json"),
                "{\"version\":\"0.0.1\"}",
            ),
        ] {
            if let Some(parent) = Path::new(&file).parent() {
                assert!(fs::create_dir_all(parent).is_ok());
            }
            assert!(fs::write(&file, text).is_ok());
        }
        format!("{home}/.nomo/plugin/bin/{engine}")
    }

    /// `~/.nomo` holds exactly the engine's own copy and the engine running setup: never the old plugin beside the
    /// new engine (the mixed-version case of NOM-378), never a file of the old copy merged in.
    fn assert_engine_copy(home: &str, engine: &str) {
        let plugin = format!("{home}/.nomo/plugin");
        for (rel, bytes) in super::super::engine_copy::FILES {
            assert_eq!(
                fs::read(format!("{plugin}/{rel}")).ok().as_deref(),
                Some(*bytes),
                "{rel}"
            );
        }
        assert!(!Path::new(&format!("{plugin}/dist/gone-in-new.mjs")).exists());
        let running = std::env::current_exe()
            .ok()
            .and_then(|p| fs::metadata(p).ok());
        assert_eq!(
            fs::metadata(engine).ok().map(|m| m.len()),
            running.map(|m| m.len()),
            "the engine running setup, not the old one"
        );
        let mark = fs::read_to_string(format!("{home}/.nomo/{APP_MARK}")).unwrap_or_default();
        assert!(
            mark.contains("nomo setup --from-engine")
                && mark.contains("the plugin built into this engine")
                && mark.contains(crate::base::version::PLUGIN_VERSION),
            "{mark}"
        );
        assert_eq!(names(home), vec![".nomo".to_owned()]);
    }

    /// `--from-engine` over an older app copy: built beside it and exchanged whole.
    #[test]
    fn a_from_engine_run_swaps_the_engines_own_copy_in_whole() {
        let dir = TestDir::new("from-engine");
        let home = dir.path().to_string_lossy().into_owned();
        let engine = old_app_copy(&home);
        let done = ctx_at(&home).copy_from_app(&AppCopy::Engine);
        assert!(done.is_ok(), "{:?}", done.err().map(|f| f.error));
        assert_engine_copy(&home, &engine);
    }

    /// A `--from-engine` run killed half way: between the two renames of the swap (`~/.nomo` missing, the old copy
    /// parked at `.swap`) and while building (a half-written `.tmp`). The next run puts the old copy back, clears
    /// the half-built one, and swaps the whole new copy in: `~/.nomo` is never left half one version.
    #[test]
    fn a_from_engine_run_recovers_from_one_killed_half_way() {
        let dir = TestDir::new("from-engine-recovers");
        let home = dir.path().to_string_lossy().into_owned();
        let engine = old_app_copy(&home);
        // pid 999999 is past every kernel's default pid range: no such process.
        assert!(fs::rename(format!("{home}/.nomo"), format!("{home}/.nomo.999999.swap")).is_ok());
        assert!(fs::create_dir_all(format!("{home}/.nomo.999998.tmp/plugin/dist")).is_ok());
        assert!(
            fs::write(
                format!("{home}/.nomo.999998.tmp/plugin/dist/half.mjs"),
                "half"
            )
            .is_ok()
        );
        let done = ctx_at(&home).copy_from_app(&AppCopy::Engine);
        assert!(done.is_ok(), "{:?}", done.err().map(|f| f.error));
        assert_engine_copy(&home, &engine);
    }

    /// Two setup runs take turns: the second blocks on the lock (no timer) until the first lets go.
    #[test]
    fn a_second_setup_run_waits_for_the_lock() {
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = TestDir::new("setup-lock");
        let state = dir.path().to_string_lossy().into_owned();
        let Ok(first) = ctx_at(&state).acquire_lock(&state, Duration::from_secs(10)) else {
            panic!("the first run takes the lock");
        };
        let (tx, rx) = mpsc::channel();
        let home = state;
        let second = std::thread::spawn(move || {
            let got = ctx_at(&home)
                .acquire_lock(&home, Duration::from_secs(10))
                .is_ok();
            let _ = tx.send(got);
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(500)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "the second run must wait while the first holds the lock"
        );
        drop(first);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(true));
        assert!(second.join().is_ok());
    }

    #[test]
    fn utc_stamps_are_calendar_dates() {
        assert_eq!(utc_stamp(0), "19700101-000000");
        assert_eq!(utc_stamp(951_782_400), "20000229-000000");
        assert_eq!(utc_stamp(1_796_699_045), "20261208-030405");
    }

    #[test]
    fn the_origin_is_read_from_git_config_text() {
        let dir = TestDir::new("git-origin");
        let co = dir.path().to_string_lossy().into_owned();
        let _ = fs::create_dir_all(format!("{co}/.git"));
        let write = |t: &str| {
            let _ = fs::write(format!("{co}/.git/config"), t);
        };
        write(
            "[core]\n\turl = https://github.com/KarrixLee/nomo.git\n[remote \"origin\"]\n\turl = git@github.com:KarrixLee/nomo.git\n",
        );
        assert!(git_origin_is_ours(&co));
        write(
            "[remote \"upstream\"]\n\turl = https://github.com/KarrixLee/nomo\n[remote \"origin\"]\n\turl = https://github.com/someone/nomo\n",
        );
        assert!(!git_origin_is_ours(&co));
        write("");
        assert!(!git_origin_is_ours(&co));
    }
}
