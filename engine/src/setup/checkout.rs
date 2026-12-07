//! `~/.nomo`: the plugin folder the checkout agents (OpenCode, Cursor, Antigravity, Devin) point their hooks
//! at. It must outlive this process (an `npx` cache does not) and must never be a host's version-pinned plugin
//! cache (deleted on upgrade), so it is a folder we own that never moves.
//!
//! Two ways to hold it:
//! - a git checkout of KarrixLee/nomo (`npx nomo-ai`, developers, `--ref`): cloned, pulled, pinned;
//! - the Nomo app's own copy (`--from <the app's plugin folder>`, NOM-340): download users may have no git, and
//!   a git command on a fresh Mac opens the Xcode tools prompt. The app runs `nomo setup --from …` on first
//!   launch and after each update; an existing git checkout of ours is replaced ONCE (one-way, not kept as a
//!   second path). An app-held `~/.nomo` is left alone by a plain run and refused to `--ref`.

use std::fs;
use std::path::Path;

use super::agents::Failure;
use super::ctx::{APP_MARK, CLONE_URL, Checkout, Ctx, REPO, RunOpts, engine_name};
use crate::base::paths::remote_is_ours;

impl Ctx {
    /// Clone `~/.nomo`, bring it up to date (or onto `--ref`), or fill it from the app. Shared by the checkout
    /// agents, so selecting several pulls once and the rest are no-ops.
    ///
    /// # Errors
    ///
    /// What stopped it (not ours, detached, no git, a failed command), and what to do by hand.
    pub fn ensure_checkout(&self, label: &str, leg: &str) -> Result<(), Failure> {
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
            _ if !Self::on_path("git") => Err(Failure::new(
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
                    "`git pull --ff-only` cannot update a detached HEAD. Re-run with --ref <branch-or-tag>\nto move the pin, or delete {co} to go back to the default branch."
                ),
            ));
        } else {
            self.say(&format!(
                "  {}",
                self.dim(&format!("{co} already exists ({at}) — updating"))
            ));
            if let Some(error) = git(&["pull", "--ff-only"]) {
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

    /// Fill `~/.nomo` from the app's plugin folder `from`: built beside it, then EXCHANGED with the old one in
    /// one atomic rename, so `~/.nomo/plugin/…` (every hook line) exists at every instant, even if this run is
    /// killed. A git checkout it replaces is never deleted: it is moved to `~/.nomo.git-backup-<time>` (a
    /// checkout can hold local work, and the owner's own is one). No git is run.
    fn copy_from_app(&self, from: &str) -> Result<(), Failure> {
        let co = &self.checkout;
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
        self.finish_interrupted();
        let tmp = format!("{co}.{}.tmp", std::process::id());
        let built = super::copy_tree(Path::new(from), Path::new(&format!("{tmp}/plugin")))
            .and_then(|()| fs::write(format!("{tmp}/{APP_MARK}"), app_mark_text(from)));
        if let Err(e) = built {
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
        // Ctrl-C between the swap and the backup move would strand the old checkout under a temporary name.
        let hold = self.sigint.hold();
        let swapped = if kind == Checkout::Missing {
            fs::rename(&tmp, co)
        } else {
            super::exchange(&tmp, co)
        };
        if let Err(e) = swapped {
            drop(hold);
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
        // `tmp` now holds what `~/.nomo` was.
        let what = match kind {
            Checkout::Git => {
                let backup = backup_name(co);
                let moved = fs::rename(&tmp, &backup);
                drop(hold);
                match moved {
                    Ok(()) => format!(
                        "replaced the git checkout in {co} with the Nomo app's copy; the checkout is kept in {backup}"
                    ),
                    Err(e) => format!(
                        "replaced the git checkout in {co} with the Nomo app's copy; the checkout is kept in {tmp} (it could not be renamed to {backup}: {e})"
                    ),
                }
            }
            Checkout::App => {
                drop(hold);
                match fs::remove_dir_all(&tmp) {
                    Ok(()) => format!("refreshed {co} from the Nomo app"),
                    Err(e) => format!(
                        "refreshed {co} from the Nomo app (the previous copy, {tmp}, could not be removed: {e})"
                    ),
                }
            }
            Checkout::Missing | Checkout::Other => {
                drop(hold);
                format!("copied the Nomo app's plugin into {co}")
            }
        };
        self.say(&format!("  {}", self.dim(&what)));
        Ok(())
    }

    /// What `~/.nomo` is, if the app's copy at `from` may replace it.
    fn fillable(&self, from: &str) -> Result<Checkout, Failure> {
        let co = &self.checkout;
        let engine = engine_name().unwrap_or("nomo");
        if !Path::new(&format!("{from}/bin/{engine}")).is_file()
            || !Path::new(&format!("{from}/scripts/run.sh")).is_file()
        {
            return Err(Failure::new(
                format!(
                    "{from} does not look like a Nomo plugin folder (no bin/{engine} or scripts/run.sh)"
                ),
                "Reinstall the Nomo app, then open it again.",
            ));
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

    /// What a killed `--from` left beside `~/.nomo` (`~/.nomo.<pid>.tmp` of a process that is gone): a git
    /// checkout there is the replaced one the run did not get to rename, so it is renamed now; anything else is
    /// a half-built or previous app copy, and goes. A live process's folder is its own business.
    fn finish_interrupted(&self) {
        let Some(name) = Path::new(&self.checkout)
            .file_name()
            .and_then(|n| n.to_str())
        else {
            return;
        };
        let prefix = format!("{name}.");
        for entry in super::dir_names(&self.home) {
            let Some(pid) = entry
                .strip_prefix(&prefix)
                .and_then(|r| r.strip_suffix(".tmp"))
                .and_then(|p| p.parse::<u32>().ok())
            else {
                continue;
            };
            if pid == std::process::id() || crate::base::procs::alive(crate::base::procs::Pid(pid))
            {
                continue;
            }
            let path = format!("{}/{entry}", self.home);
            let note = if Path::new(&format!("{path}/.git")).exists() {
                let backup = backup_name(&self.checkout);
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
}

/// `~/.nomo.git-backup-<UTC yyyymmdd-hhmmss>`, with `-<n>` when that exists already.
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
fn app_mark_text(from: &str) -> String {
    let version = super::commands::plugin_version(from);
    format!("Kept by the Nomo app (nomo setup --from). Copied from {from}, version {version}.\n")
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
