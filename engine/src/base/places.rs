//! Where a path out of an agent's request leads, found out before anybody said yes to that request.
//!
//! On Windows a path that starts with two slashes names another computer, and only LOOKING at it connects there and
//! may offer the user's sign-in proof. So such a path is never looked up, and neither is one that a link leads to:
//! links are followed here, one step at a time, never by the system.

use std::path::{Component, Path, PathBuf};

/// Links followed on the way to one place, at most.
const LINKS_MAX: usize = 32;

/// Does `path` name another computer, or may it, on Windows: two slashes of either kind in front, `\\?\UNC\` and the
/// devices of `\\.\` too. Not `\\?\C:\`, which is a drive. `\??\` is Windows' own inner spelling of `\\?\`.
pub fn is_network(path: &str) -> bool {
    let slash = |b: &u8| matches!(b, b'/' | b'\\');
    match path.as_bytes() {
        [b'\\', b'\\', b'?', b'\\', drive, b':', b'\\', ..] if drive.is_ascii_alphabetic() => false,
        [a, b, ..] if slash(a) && slash(b) => true,
        [a, b'?', b'?', b, ..] => slash(a) && slash(b),
        _ => false,
    }
}

/// [`is_network`], on Windows. Elsewhere two slashes are one.
pub fn is_far(path: &str) -> bool {
    cfg!(windows) && is_network(path)
}

/// What is asked of the disk.
#[derive(Clone, Copy)]
pub struct Disk<'a> {
    pub on_windows: bool,
    /// Where the link at a path leads; `None` when it is none.
    pub link: &'a dyn Fn(&Path) -> Option<PathBuf>,
}

/// This computer's own.
pub const DISK: Disk<'static> = Disk {
    on_windows: cfg!(windows),
    link: &|path| std::fs::read_link(path).ok(),
};

impl std::fmt::Debug for Disk<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Disk")
            .field("on_windows", &self.on_windows)
            .finish_non_exhaustive()
    }
}

impl Disk<'_> {
    fn is_far(self, path: &Path) -> bool {
        self.on_windows && is_network(&path.to_string_lossy())
    }

    /// The place `path` leads to, every link followed, also one to a file that is not there yet.
    ///
    /// # Errors
    ///
    /// The path that is not to be looked up: one on another computer, or one past [`LINKS_MAX`] links.
    pub fn follow(self, path: &Path) -> Result<PathBuf, PathBuf> {
        self.follow_up_to(path, LINKS_MAX)
    }

    fn follow_up_to(self, path: &Path, links: usize) -> Result<PathBuf, PathBuf> {
        if self.is_far(path) {
            return Err(path.to_path_buf());
        }
        // Text only, and as Windows would read it: its `..` goes back before any link is followed.
        let Ok(full) = std::path::absolute(path) else {
            return Err(path.to_path_buf());
        };
        if self.is_far(&full) {
            return Err(full);
        }
        let mut at = PathBuf::new();
        let mut parts = full.components();
        while let Some(part) = parts.next() {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    at.pop();
                }
                Component::Normal(name) => {
                    at.push(name);
                    let Some(to) = (self.link)(&at) else {
                        continue;
                    };
                    at.pop();
                    let far = self.is_far(&to);
                    let mut next = if far { to } else { at.join(to) };
                    next.extend(parts);
                    return match links.checked_sub(1) {
                        Some(left) if !far => self.follow_up_to(&next, left),
                        _ => Err(next),
                    };
                }
                Component::Prefix(_) | Component::RootDir => at.push(part),
            }
        }
        Ok(at)
    }
}

/// Do both lead to the same file or folder? Also asks the disk how the names are really written: on a Mac and on
/// Windows `Proj` may be `proj`.
pub fn same_place(a: &str, b: &str) -> bool {
    let place = |path: &str| DISK.follow(Path::new(path)).ok().map(|p| as_on_disk(&p));
    place(a).is_some_and(|a| Some(a) == place(b))
}

/// `path` (no links left in it) as the disk writes it, as far as it is there.
fn as_on_disk(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|a| {
            let real = std::fs::canonicalize(a).ok()?;
            Some(real.join(path.strip_prefix(a).ok()?))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn paths_to_another_computer_are_told_apart() {
        for far in [
            r"\\evil.example\x",
            "//evil.example/x",
            r"\/evil.example\x",
            r"/\evil.example/x",
            r"\\?\UNC\evil.example\x",
            r"\\?\unc\evil.example\x",
            "//?/UNC/evil.example/x",
            r"\\?/UNC\evil.example\x",
            r"\\.\UNC\evil.example\x",
            r"\\.\pipe\x",
            r"\??\UNC\evil.example\x",
            r"\\?\C:",
            r"\\",
        ] {
            assert!(is_network(far), "{far}");
        }
        for near in [
            r"\\?\C:\Users\u",
            r"C:\Users\u",
            "C:/Users/u",
            r"C:\a\\b",
            r"\Users\u",
            "/home/u",
            r"a\\b",
            "a",
            "",
        ] {
            assert!(!is_network(near), "{near}");
        }
    }

    /// Neither such a path nor anything a link to one leads to is ever asked about on disk.
    #[test]
    fn another_computer_is_never_looked_up() {
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        let work = Path::new(root).join("w");
        let asked = RefCell::new(Vec::new());
        let link = |path: &Path| {
            asked.borrow_mut().push(path.to_path_buf());
            let name = path.file_name()?.to_str()?;
            match name {
                "slashes" => Some("//evil.example/s".into()),
                "backslashes" => Some(r"\\evil.example\s".into()),
                "verbatim" => Some(r"\\?\UNC\evil.example\s".into()),
                "hop" => Some("slashes".into()),
                "near" => Some("there".into()),
                "round" => Some("round".into()),
                _ => None,
            }
        };
        let disk = Disk {
            on_windows: true,
            link: &link,
        };
        for far in [
            r"\\evil.example\x\y",
            "//evil.example/x",
            r"/\evil.example\x",
        ] {
            assert_eq!(disk.follow(Path::new(far)), Err(far.into()));
        }
        assert_eq!(*asked.borrow(), [""; 0].map(PathBuf::from));
        for (name, stops) in [
            ("slashes", "//evil.example/s"),
            ("backslashes", r"\\evil.example\s"),
            ("verbatim", r"\\?\UNC\evil.example\s"),
            ("hop", "//evil.example/s"),
        ] {
            let stopped = disk.follow(&work.join(name).join("deep").join("a"));
            let stops = Path::new(stops).join("deep").join("a");
            assert_eq!(stopped, Err(stops), "{name}");
        }
        let there = work.join("there").join("a");
        assert_eq!(disk.follow(&work.join("near").join("a")), Ok(there));
        assert!(disk.follow(&work.join("round")).is_err(), "a ring of links");
        for path in asked.borrow().iter() {
            let text = path.to_str().unwrap();
            assert!(path.starts_with(&work) && !text.contains("evil"), "{text}");
        }
        // Elsewhere two slashes are one.
        let unix = Disk {
            on_windows: false,
            link: &|_| None,
        };
        assert!(unix.follow(Path::new("//evil.example/x")).is_ok());
    }
}
