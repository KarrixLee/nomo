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
            Checkout::Other => Err(Failure::new(
                format!("{co} exists but is not a git checkout"),
                format!(
                    "Move it aside and re-run, or run the installer from a checkout you already have:\n    {own}"
                ),
            )),
            Checkout::Git => self.update_git(label, &own),
            Checkout::Missing => self.clone_fresh(label),
        }
    }

    fn update_git(&self, label: &str, own: &str) -> Result<(), Failure> {
        let co = &self.checkout;
        if !Self::on_path("git") {
            return Err(Failure::new(
                "`git` is not on PATH",
                format!("{label} installs from a checkout; install git and re-run."),
            ));
        }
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
        let at = if branch.is_empty() {
            let described = self.git(&["describe", "--tags", "--always"]);
            format!(
                "detached at {}",
                if described.is_empty() {
                    "?"
                } else {
                    described.as_str()
                }
            )
        } else {
            branch.clone()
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

    fn clone_fresh(&self, label: &str) -> Result<(), Failure> {
        let co = &self.checkout;
        if !Self::on_path("git") {
            return Err(Failure::new(
                "`git` is not on PATH",
                format!("{label} installs from a checkout; install git and re-run."),
            ));
        }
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

    /// Fill `~/.nomo` from the app's plugin folder `from`: built beside it, then swapped in, so a crash never
    /// leaves half a folder and the hook paths (`~/.nomo/plugin/…`) never change. No git is run.
    fn copy_from_app(&self, from: &str) -> Result<(), Failure> {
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
        if self.dry {
            self.say(&format!(
                "  {} copy {from} to {}",
                self.dim("would run:"),
                self.plugin()
            ));
            return Ok(());
        }
        let pid = std::process::id();
        let tmp = format!("{co}.{pid}.tmp");
        let old = format!("{co}.{pid}.old");
        let _ = fs::remove_dir_all(&tmp);
        let built = super::copy_tree(Path::new(from), Path::new(&format!("{tmp}/plugin")))
            .and_then(|()| fs::write(format!("{tmp}/{APP_MARK}"), app_mark_text(from)));
        if let Err(e) = built {
            let _ = fs::remove_dir_all(&tmp);
            return Err(Failure::new(
                format!("could not copy {from} to {tmp}: {e}"),
                "Check free disk space, then open the Nomo app again.",
            ));
        }
        let had = kind != Checkout::Missing;
        let swapped = (if had { fs::rename(co, &old) } else { Ok(()) }).and_then(|()| {
            fs::rename(&tmp, co).inspect_err(|_| {
                if had {
                    let _ = fs::rename(&old, co);
                }
            })
        });
        let _ = fs::remove_dir_all(&tmp);
        if let Err(e) = swapped {
            return Err(Failure::new(
                format!("could not replace {co}: {e}"),
                "Nothing was changed. Check that the folder is yours, then open the Nomo app again.",
            ));
        }
        let _ = fs::remove_dir_all(&old);
        let what = match kind {
            Checkout::Git => format!("replaced the git checkout in {co} with the Nomo app's copy"),
            Checkout::App => format!("refreshed {co} from the Nomo app"),
            _ => format!("copied the Nomo app's plugin into {co}"),
        };
        self.say(&format!("  {}", self.dim(&what)));
        Ok(())
    }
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
