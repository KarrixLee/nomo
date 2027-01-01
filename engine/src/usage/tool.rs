//! What the usage adapters share about a provider's command-line tool: its version, how a failed run is named,
//! and file times.

use std::path::Path;

use super::Why;
use super::sandbox::RunError;

/// A dotted `major.minor.patch` version, compared numerically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

/// The version a `--version` printed: the first word that reads as `x.y.z` (a leading `v` allowed).
pub fn parse_version(text: &str) -> Option<(Version, &str)> {
    text.split_whitespace().find_map(|word| {
        let digits = word.strip_prefix('v').unwrap_or(word);
        let mut parts = digits.split('.').map(|p| p.parse::<u32>().ok());
        match (parts.next(), parts.next(), parts.next()) {
            (Some(Some(a)), Some(Some(b)), Some(Some(c))) => Some((Version(a, b, c), digits)),
            _ => None,
        }
    })
}

/// The short code of a run that gave no output.
pub(super) fn run_why(e: RunError) -> Why {
    match e {
        RunError::Spawn(_) => Why::Spawn,
        RunError::Timeout => Why::Timeout,
        RunError::TooLarge => Why::TooLarge,
        RunError::Io => Why::Exit,
    }
}

/// When `path` itself (never what it links to) last changed, as epoch ms. One stat.
pub(super) fn mtime_ms(path: &Path) -> Option<i64> {
    system_ms(std::fs::symlink_metadata(path).ok()?.modified().ok()?)
}

/// A file time as epoch ms (`None` before 1970).
pub fn system_ms(t: std::time::SystemTime) -> Option<i64> {
    let since = t.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}
