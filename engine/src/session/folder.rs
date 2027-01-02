//! A session's project folder as the phone sees it: display label, grouping key, and the live git branch
//! read from the folder's pinned paths (`shared.ts:909-1092`: `folderKeyFromCwd`, `resolveGitDir`,
//! `branchFromHead`, `sessionBranch`, `folderIdentity`).
//!
//! File reads only, never a `git` subprocess: this runs on every hook event and a hook blocks the agent.
//! A project's own files say where its git folder is, so on Windows a place on another computer is never looked
//! up (`base::places`): such a folder has no branch.

use std::path::{Path, PathBuf};

use crate::base::fsx;
use crate::base::jsstr::{is_js_line_terminator, js_trim, utf16_prefix};
use crate::base::paths::node;
use crate::base::places::{DISK, Disk, is_network};
use crate::crypto::{hex, kdf};

/// Hex characters of the cwd digest in the blob: 48 bits, collision-free for one machine's folders.
pub const FOLDER_KEY_HEX_CHARS: usize = 12;
/// Cap on the sealed branch name, in UTF-16 units (ref names are user-controlled and unbounded).
pub const BRANCH_MAX_CHARS: usize = 60;
/// How many directories the `.git` search climbs before giving up.
const GIT_DIR_WALK_MAX_DEPTH: usize = 64;
/// `.git` pointer files and `HEAD` are a line or two; a larger file is not git's.
const GIT_FILE_READ_LIMIT: usize = 64 * 1024;

/// The folder identity a record pins: always derived together from ONE cwd, so no caller can pair one
/// folder's name with another folder's key or branch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FolderIdentity {
    /// `basename(cwd)`, or `"session"` when the cwd is unknown.
    pub label: String,
    /// The grouping key; absent when the cwd was unknown (or the pin predates the key).
    pub folder_key: Option<String>,
    /// The pinned absolute cwd. LOCAL ONLY: never sealed (the key exists so the wire carries a digest).
    pub cwd: Option<String>,
    /// The git dir `cwd` resolved to, cached so later events read one small `HEAD`. Local only.
    pub git_dir: Option<String>,
}

impl FolderIdentity {
    /// This identity as a pin, for a producer that pinned the folder itself (the OpenCode bridge resolves
    /// each plugin instance's directory once and pins every frame to it).
    pub fn as_pin(&self) -> FolderPin<'_> {
        FolderPin {
            label: Some(&self.label),
            folder_key: self.folder_key.as_deref(),
            cwd: self.cwd.as_deref(),
            git_dir: self.git_dir.as_deref(),
        }
    }
}

/// A pin read from an existing record (or the bare label older callers pass).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderPin<'a> {
    pub label: Option<&'a str>,
    pub folder_key: Option<&'a str>,
    pub cwd: Option<&'a str>,
    pub git_dir: Option<&'a str>,
}

impl<'a> FolderPin<'a> {
    /// A pin that is only a label (the positional callers that predate the key).
    pub fn label_only(label: &'a str) -> Self {
        Self {
            label: Some(label),
            folder_key: None,
            cwd: None,
            git_dir: None,
        }
    }
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.filter(|v| !v.is_empty())
}

/// First 12 hex of SHA-256 over the UTF-8 absolute cwd. A hash, not the path: the exact cwd is local-only,
/// and a truncated digest reveals no more than the basename while still separating two `api` checkouts.
pub fn folder_key_from_cwd(cwd: &str) -> Option<String> {
    if cwd.is_empty() {
        return None;
    }
    let digest = hex(&kdf::sha256(cwd.as_bytes()));
    digest.get(..FOLDER_KEY_HEX_CHARS).map(str::to_owned)
}

/// The `gitdir:` target of a `.git` FILE (a worktree or submodule), resolved against the directory holding
/// that file. Mirrors `/^[ \t]*gitdir:[ \t]*(.+?)[ \t\r]*$/m` exactly, backtracking included: the first
/// line that matches wins, and a pointer of only whitespace keeps its last whitespace character.
fn git_dir_pointer(disk: Disk<'_>, content: &str, containing_dir: &str) -> Option<String> {
    for line in content.split(is_js_line_terminator) {
        let Some(rest) = line.trim_start_matches([' ', '\t']).strip_prefix("gitdir:") else {
            continue;
        };
        if rest.is_empty() {
            continue; // `.+?` needs a character: this line does not match, a later one may
        }
        let lead_trimmed = rest.trim_start_matches([' ', '\t']);
        let target = if lead_trimmed.is_empty() {
            // `[ \t]*` gives its last character back to `.+?`.
            rest.get(rest.len() - 1..).unwrap_or(rest)
        } else {
            lead_trimmed.trim_end_matches([' ', '\t', '\r'])
        };
        // Judged as it is written: resolving may turn `\\?\UNC\…` into a path below this folder.
        if target.is_empty() || (disk.on_windows && is_network(target)) {
            return None;
        }
        return Some(if node::is_absolute(target) {
            target.to_owned()
        } else {
            node::resolve(containing_dir, target)
        });
    }
    None
}

/// The file or folder `path` leads to; `None` when that may be on another computer, before anything there is
/// asked for. Only Windows needs it: elsewhere the path is used as it is.
fn nearby(disk: Disk<'_>, path: &Path) -> Option<PathBuf> {
    if disk.on_windows {
        disk.follow(path).ok()
    } else {
        Some(path.to_path_buf())
    }
}

/// The git directory governing `cwd`, walking UP (sessions often start in a subdirectory). A `.git` FILE
/// ends the walk whether or not it parses: it IS the repository boundary, and an ancestor's branch would
/// be a confident wrong answer for a submodule.
pub fn resolve_git_dir(cwd: &str) -> Option<String> {
    resolve_git_dir_on(DISK, cwd)
}

fn resolve_git_dir_on(disk: Disk<'_>, cwd: &str) -> Option<String> {
    if cwd.is_empty() {
        return None;
    }
    nearby(disk, Path::new(cwd))?;
    let mut dir = cwd.to_owned();
    for _ in 0..GIT_DIR_WALK_MAX_DEPTH {
        let candidate = node::join(&dir, ".git");
        let place = nearby(disk, Path::new(&candidate))?;
        if let Ok(meta) = std::fs::metadata(&place) {
            if meta.is_dir() {
                return Some(candidate);
            }
            if meta.is_file() {
                let content =
                    fsx::read_limited_following(&place, GIT_FILE_READ_LIMIT).unwrap_or_default();
                return git_dir_pointer(disk, &content, &dir)
                    .filter(|to| nearby(disk, Path::new(to)).is_some());
            }
        }
        let parent = node::dirname(&dir);
        if parent == dir {
            return None;
        }
        dir = parent;
    }
    None
}

/// The branch (or a detached HEAD's 7-char short id) `<gitDir>/HEAD` names, capped at 60 UTF-16 units;
/// `None` for any other ref, an empty or malformed file, or none at all.
pub fn branch_from_head(git_dir: &str) -> Option<String> {
    branch_from_head_on(DISK, git_dir)
}

fn branch_from_head_on(disk: Disk<'_>, git_dir: &str) -> Option<String> {
    if git_dir.is_empty() {
        return None;
    }
    let head = nearby(disk, &Path::new(git_dir).join("HEAD"))?;
    let head = fsx::read_limited_following(&head, GIT_FILE_READ_LIMIT).ok()?;
    let first = js_trim(head.split('\n').next().unwrap_or(""));
    if first.is_empty() {
        return None;
    }
    if let Some(rest) = first.strip_prefix("ref:") {
        // `^ref:[ \t]*refs\/heads\/(.+)$` without /m: `.` stops at a line terminator, so a name with one
        // inside does not match at all.
        let name = rest
            .trim_start_matches([' ', '\t'])
            .strip_prefix("refs/heads/")?;
        if name.is_empty() || name.contains(is_js_line_terminator) {
            return None;
        }
        let name = js_trim(name);
        return (!name.is_empty()).then(|| utf16_prefix(name, BRANCH_MAX_CHARS).into_owned());
    }
    let is_object_id = |len: usize| {
        first.len() == len
            && first
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    if is_object_id(40) || is_object_id(64) {
        return first.get(..7).map(str::to_owned);
    }
    None
}

/// The LIVE branch of a session's pinned folder: the cached git dir first, else a fresh walk from the
/// pinned cwd. The paths are pinned; HEAD is re-read every time, so a `git checkout` reaches the phone.
/// A pin with a label but no cwd gets no branch, never the event's cwd (which the shell may have left).
pub fn session_branch(cwd: Option<&str>, git_dir: Option<&str>) -> Option<String> {
    let cached = non_empty(git_dir);
    if let Some(cached) = cached
        && let Some(branch) = branch_from_head(cached)
    {
        return Some(branch);
    }
    let fresh = resolve_git_dir(cwd.unwrap_or(""))?;
    if Some(fresh.as_str()) == cached {
        return None; // the same dead cache, re-derived
    }
    branch_from_head(&fresh)
}

/// Both halves of the folder identity from one source (`folderIdentity`): a pin with a non-empty label
/// wins and carries only its own non-empty keys (a mid-session `cd` must not move the row); otherwise
/// everything is derived from the event's cwd, including the git dir the branch will be read from.
pub fn folder_identity(cwd: Option<&str>, pin: Option<FolderPin<'_>>) -> FolderIdentity {
    if let Some(pin) = pin
        && let Some(label) = non_empty(pin.label)
    {
        return FolderIdentity {
            label: label.to_owned(),
            folder_key: non_empty(pin.folder_key).map(str::to_owned),
            cwd: non_empty(pin.cwd).map(str::to_owned),
            git_dir: non_empty(pin.git_dir).map(str::to_owned),
        };
    }
    match non_empty(cwd) {
        Some(cwd) => FolderIdentity {
            label: node::basename(cwd).to_owned(),
            folder_key: folder_key_from_cwd(cwd),
            cwd: Some(cwd.to_owned()),
            git_dir: resolve_git_dir(cwd),
        },
        None => FolderIdentity {
            label: "session".to_owned(),
            ..FolderIdentity::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use crate::crypto::vectors::{rows, str_at};

    #[cfg(unix)] // Windows: the vectors are written with Unix paths, not built yet
    #[test]
    fn folder_vectors() {
        for r in rows("m2-folder.json") {
            let name = str_at(&r, "/name");
            let input = &r["input"];
            let expected = &r["expected"];
            if name.starts_with("folderKey") {
                assert_eq!(
                    folder_key_from_cwd(input["cwd"].as_str().unwrap()).as_deref(),
                    expected["folderKey"].as_str(),
                    "{name}"
                );
            } else if name.starts_with("branchFromHead") {
                let dir = TestDir::new("head");
                if let Some(head) = input["head"].as_str() {
                    std::fs::write(dir.path().join("HEAD"), head).unwrap();
                }
                assert_eq!(
                    branch_from_head(dir.path().to_str().unwrap()).as_deref(),
                    expected["branch"].as_str(),
                    "{name}"
                );
            } else if name.starts_with("resolveGitDir") {
                let dir = TestDir::new("gitdir");
                let root = dir.path().to_str().unwrap();
                for e in input["layout"].as_array().unwrap() {
                    let p = dir.path().join(e["path"].as_str().unwrap());
                    if e["kind"] == "dir" {
                        std::fs::create_dir_all(&p).unwrap();
                    } else {
                        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                        std::fs::write(&p, e["content"].as_str().unwrap_or("")).unwrap();
                    }
                }
                let cwd = input["cwd"].as_str().unwrap();
                let start = format!("{root}/{cwd}");
                let got = resolve_git_dir(&start).map(|g| g.replace(root, "<root>"));
                assert_eq!(got.as_deref(), expected["gitDir"].as_str(), "{name}");
            } else if name.starts_with("folderIdentity") {
                let pinned = &input["pinned"];
                let pin = match pinned {
                    serde_json::Value::String(s) => Some(FolderPin::label_only(s)),
                    serde_json::Value::Object(o) => Some(FolderPin {
                        label: o.get("label").and_then(|v| v.as_str()),
                        folder_key: o.get("folderKey").and_then(|v| v.as_str()),
                        cwd: o.get("cwd").and_then(|v| v.as_str()),
                        git_dir: o.get("gitDir").and_then(|v| v.as_str()),
                    }),
                    _ => None,
                };
                let id = folder_identity(input["cwd"].as_str(), pin);
                let mut text = serde_json::json!({ "label": id.label });
                for (k, v) in [
                    ("folderKey", &id.folder_key),
                    ("cwd", &id.cwd),
                    ("gitDir", &id.git_dir),
                ] {
                    if let Some(v) = v {
                        text[k] = v.as_str().into();
                    }
                }
                assert_eq!(
                    crate::base::json::to_js_json(&text).unwrap(),
                    str_at(&r, "/expected/identityText"),
                    "{name}"
                );
            } else {
                panic!("unhandled folder row {name}");
            }
        }
    }

    #[test]
    fn session_branch_prefers_the_cache_and_falls_back_to_a_walk() {
        let dir = TestDir::new("branch");
        let root = dir.path().to_str().unwrap().to_owned();
        std::fs::create_dir_all(dir.path().join("r/.git")).unwrap();
        std::fs::write(dir.path().join("r/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let cwd = format!("{root}/r");
        assert_eq!(session_branch(Some(&cwd), None).as_deref(), Some("main"));
        assert_eq!(
            session_branch(Some(&cwd), Some(&format!("{root}/gone/.git"))).as_deref(),
            Some("main"),
            "stale cache re-walks"
        );
        assert_eq!(
            session_branch(None, Some(&format!("{root}/gone/.git"))),
            None,
            "no pinned cwd, no branch"
        );
        assert_eq!(session_branch(None, None), None);
    }

    const WINDOWS: Disk<'static> = Disk {
        on_windows: true,
        ..DISK
    };

    /// On Windows a `.git` file that names another computer gives no git folder, and a pin from before is not
    /// read either.
    #[test]
    fn a_git_folder_on_another_computer_is_never_used() {
        let dir = TestDir::new("far-gitdir");
        let cwd = dir.path().to_str().unwrap();
        let pointer = dir.path().join(".git");
        for far in [
            r"\\evil.example\x",
            "//evil.example/x",
            r"/\evil.example\x",
            r"\\?\UNC\evil.example\x",
            r"\\.\UNC\evil.example\x",
            r"\??\UNC\evil.example\x",
        ] {
            std::fs::write(&pointer, format!("gitdir: {far}\n")).unwrap();
            assert_eq!(resolve_git_dir_on(WINDOWS, cwd), None, "{far}");
            assert_eq!(branch_from_head_on(WINDOWS, far), None, "{far}");
            assert_eq!(resolve_git_dir_on(WINDOWS, far), None, "{far}");
        }
        std::fs::create_dir(dir.path().join("near")).unwrap();
        std::fs::write(dir.path().join("near/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(&pointer, "gitdir: near\n").unwrap();
        let near = resolve_git_dir_on(WINDOWS, cwd).unwrap();
        assert_eq!(branch_from_head_on(WINDOWS, &near).as_deref(), Some("main"));
    }

    /// Two slashes in front are one on macOS and Linux, so there the "other computer" is a real folder: a look at it
    /// would find the branch. Named by the `.git` file, by a link on the way, or by a link in place of `HEAD`.
    #[cfg(unix)]
    #[test]
    fn nothing_on_another_computer_is_opened() {
        use std::os::unix::fs::symlink;
        let dir = TestDir::new("far-opened");
        let root = dir.path().to_str().unwrap();
        let at = |rel: &str| dir.path().join(rel);
        for d in ["real", "named", "linked", "head", "head/.git", "dot"] {
            std::fs::create_dir(at(d)).unwrap();
        }
        std::fs::write(at("real/HEAD"), "ref: refs/heads/main\n").unwrap();
        let far = format!("/{root}/real");
        std::fs::write(at("named/.git"), format!("gitdir: {far}\n")).unwrap();
        symlink(&far, at("linked/to")).unwrap();
        std::fs::write(at("linked/.git"), "gitdir: to\n").unwrap();
        symlink(format!("{far}/HEAD"), at("head/.git/HEAD")).unwrap();
        symlink(&far, at("dot/.git")).unwrap();
        for project in ["named", "linked", "head", "dot"] {
            let branch = |disk| {
                let git_dir = resolve_git_dir_on(disk, at(project).to_str().unwrap())?;
                branch_from_head_on(disk, &git_dir)
            };
            assert_eq!(branch(DISK).as_deref(), Some("main"), "{project}");
            assert_eq!(branch(WINDOWS), None, "{project}");
        }
        assert_eq!(branch_from_head_on(WINDOWS, &far), None);
    }

    /// `spec/vectors/ledger-shared-folder.json`: `sessionBranch({cwd, gitDir})` over a layout built under a
    /// fresh temp root (input paths relative to it).
    #[test]
    fn ledger_shared_folder_vectors() {
        for r in rows("ledger-shared-folder.json") {
            let name = str_at(&r, "/name");
            let input = &r["input"];
            let dir = TestDir::new("ledger-folder");
            for e in input["layout"].as_array().unwrap() {
                let p = dir.path().join(e["path"].as_str().unwrap());
                if e["kind"] == "dir" {
                    std::fs::create_dir_all(&p).unwrap();
                } else {
                    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                    std::fs::write(&p, e["content"].as_str().unwrap()).unwrap();
                }
            }
            let at = |key: &str| {
                input[key]
                    .as_str()
                    .map(|rel| dir.path().join(rel).to_string_lossy().into_owned())
            };
            assert_eq!(
                session_branch(at("cwd").as_deref(), at("gitDir").as_deref()).as_deref(),
                r["expected"]["branch"].as_str(),
                "{name}"
            );
        }
    }
}
