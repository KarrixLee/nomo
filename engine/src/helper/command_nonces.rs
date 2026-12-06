//! The phone-command replay set, kept across helper restarts in `<CC_DIR>/command-nonces.json` (plan D85;
//! the restart gap of security review F5). No TypeScript twin: `seenCommandNonces` lives in memory only.
//!
//! WHY: a sealed command (`interrupt-session`, `send-message`, …) is refused once its nonce has been seen,
//! and refused anyway once its sealed `ts` is older than the 120 s queue TTL. If the set lives only in
//! memory, a helper restart empties it, and a command captured on the Wi-Fi (or re-delivered by a
//! compromised relay) could run a second time in the 150 s after the restart. So each nonce is kept, on
//! disk, until no copy of its command can pass the freshness check any more.
//!
//! COST: commands are rare (a user tap), so the whole file (at most [`COMMAND_NONCES_MAX`] entries, about
//! 45 KB) is rewritten atomically once per accepted command, BEFORE the command acts. Nothing here runs on a
//! hook or on a sweep without a command.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::base::clock::UnixMillis;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::to_js_json;
use crate::crypto::{hex, kdf};

use super::commands::{COMMAND_FUTURE_SKEW_MS, COMMAND_TTL_MS};

/// Live nonces at most. Sized as the in-memory set was (`SEEN_NONCES_MAX`): intake inside one TTL is well
/// under 250 commands, so a full set means a flood from a key holder, and it is refused, never evicted.
pub const COMMAND_NONCES_MAX: usize = 512;
/// The file is at most 512 entries of a 64-character key and an epoch; anything bigger is not ours.
const READ_LIMIT: usize = 128 * 1024;
const FILE_VERSION: u8 = 1;

/// Why a nonce was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonceRefusal {
    /// Seen while its command can still pass the freshness check: a replay.
    Seen,
    /// Every place holds a live nonce: refused rather than forget one.
    Full,
    /// The set could not be saved, so a restart could forget this nonce: the command is not run.
    Unsaved,
}

/// Why a load started empty (one trace line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadNote {
    Absent,
    Corrupt,
}

impl LoadNote {
    pub const fn as_str(self) -> &'static str {
        match self {
            LoadNote::Absent => "absent",
            LoadNote::Corrupt => "corrupt",
        }
    }
}

/// `{"v":1,"nonces":{"<sha256 hex of the nonce>":<expiry epoch ms>,…}}`. The nonce is stored hashed: every
/// entry has the same small size whatever the phone sent, and the file holds nothing a command carried.
#[derive(Deserialize)]
struct NonceFile {
    v: u8,
    nonces: HashMap<String, i64>,
}

/// [`NonceFile`] as written, borrowing the live set.
#[derive(Serialize)]
struct NonceFileOut<'a> {
    v: u8,
    nonces: &'a HashMap<String, i64>,
}

/// The replay set. `path` is `None` for a set that is never saved (tests of the drain).
#[derive(Debug)]
pub struct CommandNonces {
    path: Option<PathBuf>,
    expiry: HashMap<String, i64>,
}

impl CommandNonces {
    /// A set that lives in memory only.
    pub fn in_memory() -> Self {
        CommandNonces {
            path: None,
            expiry: HashMap::new(),
        }
    }

    /// Load `path` at `now`, dropping expired entries. A missing, oversized, linked or unparseable file
    /// starts empty (the note says which, for one trace line); a load never fails the helper.
    pub fn load(path: PathBuf, now: UnixMillis) -> (Self, Option<LoadNote>) {
        let (expiry, note) = match fsx::read_limited(&path, READ_LIMIT) {
            Err(fsx::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                (HashMap::new(), Some(LoadNote::Absent))
            }
            Err(_) => (HashMap::new(), Some(LoadNote::Corrupt)),
            Ok(text) => match parse_live(&text, now) {
                Some(live) => (live, None),
                None => (HashMap::new(), Some(LoadNote::Corrupt)),
            },
        };
        (
            CommandNonces {
                path: Some(path),
                expiry,
            },
            note,
        )
    }

    /// Take `nonce`, sealed at `ts` (already checked fresh), at `now`; saved before this returns `Ok`.
    ///
    /// # Errors
    ///
    /// [`NonceRefusal`]: seen, full, or not saved (the nonce is still held in memory, so this process keeps
    /// refusing its replays).
    pub fn remember(&mut self, nonce: &str, ts: f64, now: UnixMillis) -> Result<(), NonceRefusal> {
        let key = hex(&kdf::sha256(nonce.as_bytes()));
        if self.expiry.contains_key(&key) {
            return Err(NonceRefusal::Seen);
        }
        self.expiry.retain(|_, until| *until >= now.0);
        if self.expiry.len() >= COMMAND_NONCES_MAX {
            return Err(NonceRefusal::Full);
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a fresh ts is an epoch-ms value far inside i64; `as` saturates otherwise"
        )]
        let until = ((ts + COMMAND_TTL_MS + COMMAND_FUTURE_SKEW_MS).ceil()) as i64;
        self.expiry.insert(key, until);
        self.save().map_err(|()| NonceRefusal::Unsaved)
    }

    /// Rewrite the file (0600, atomic). Nothing to do for an in-memory set.
    fn save(&self) -> Result<(), ()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let file = NonceFileOut {
            v: FILE_VERSION,
            nonces: &self.expiry,
        };
        let text = to_js_json(&file).map_err(|_| ())?;
        fsx::atomic_write(path, text.as_bytes(), Some(MODE_OWNER_ONLY)).map_err(|_| ())
    }

    pub fn len(&self) -> usize {
        self.expiry.len()
    }

    pub fn is_empty(&self) -> bool {
        self.expiry.is_empty()
    }
}

/// The live entries of a `command-nonces.json` text at `now` (at most [`COMMAND_NONCES_MAX`]; malformed
/// keys skipped), or `None` when the text is not that file. Pure; also what the `command_nonces` fuzz target
/// drives.
pub fn parse_live(text: &str, now: UnixMillis) -> Option<HashMap<String, i64>> {
    let file = serde_json::from_str::<NonceFile>(text).ok()?;
    (file.v == FILE_VERSION).then(|| {
        file.nonces
            .into_iter()
            .filter(|(key, until)| is_key(key) && *until >= now.0)
            .take(COMMAND_NONCES_MAX)
            .collect()
    })
}

/// A SHA-256 hex key, as [`CommandNonces::remember`] writes it.
fn is_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
// Unix only for now: the nonce file is an owner-only state file, not built on Windows yet.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::os::unix::fs::PermissionsExt;

    const NOW: i64 = 1_800_000_000_000;

    #[expect(clippy::cast_precision_loss, reason = "test epoch values")]
    fn ts(ms: i64) -> f64 {
        ms as f64
    }

    #[test]
    fn a_replay_after_a_restart_is_refused() {
        let dir = TestDir::new("cmd-nonces");
        let path = dir.path().join("command-nonces.json");
        let (mut first, note) = CommandNonces::load(path.clone(), UnixMillis(NOW));
        assert_eq!(note, Some(LoadNote::Absent));
        first.remember("n-1", ts(NOW), UnixMillis(NOW)).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(first); // the helper restarts
        let (mut second, note) = CommandNonces::load(path, UnixMillis(NOW + 30_000));
        assert_eq!(note, None);
        assert_eq!(
            second.remember("n-1", ts(NOW), UnixMillis(NOW + 30_000)),
            Err(NonceRefusal::Seen)
        );
        second
            .remember("n-2", ts(NOW + 30_000), UnixMillis(NOW + 30_000))
            .unwrap();
    }

    #[test]
    fn expired_entries_are_dropped_at_load_and_the_file_holds_no_nonce() {
        let dir = TestDir::new("cmd-nonces-exp");
        let path = dir.path().join("command-nonces.json");
        let (mut set, _) = CommandNonces::load(path.clone(), UnixMillis(NOW));
        set.remember("old", ts(NOW), UnixMillis(NOW)).unwrap();
        set.remember("new", ts(NOW + 100_000), UnixMillis(NOW + 100_000))
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("old") && !text.contains("new"), "{text}");
        // `old` can pass the freshness check until NOW + 120 s, and is kept until NOW + 150 s.
        let (kept, _) = CommandNonces::load(path.clone(), UnixMillis(NOW + 150_000));
        assert_eq!(kept.len(), 2);
        let (pruned, _) = CommandNonces::load(path, UnixMillis(NOW + 150_001));
        assert_eq!(pruned.len(), 1);
    }

    #[test]
    fn a_corrupt_or_planted_file_starts_empty() {
        let dir = TestDir::new("cmd-nonces-bad");
        let path = dir.path().join("command-nonces.json");
        for text in [
            "not json".to_owned(),
            r#"{"v":2,"nonces":{}}"#.to_owned(),
            r#"{"v":1,"nonces":[]}"#.to_owned(),
            "x".repeat(READ_LIMIT + 1),
        ] {
            std::fs::write(&path, &text).unwrap();
            let (set, note) = CommandNonces::load(path.clone(), UnixMillis(NOW));
            assert!(set.is_empty());
            assert_eq!(note, Some(LoadNote::Corrupt), "{text:.40}");
        }
        // A malformed entry is skipped, the rest kept.
        let good = hex(&kdf::sha256(b"n"));
        std::fs::write(
            &path,
            format!(
                r#"{{"v":1,"nonces":{{"zz":{},"{good}":{}}}}}"#,
                NOW + 1,
                NOW + 1
            ),
        )
        .unwrap();
        let (mut set, note) = CommandNonces::load(path.clone(), UnixMillis(NOW));
        assert_eq!((set.len(), note), (1, None));
        assert_eq!(
            set.remember("n", ts(NOW), UnixMillis(NOW)),
            Err(NonceRefusal::Seen)
        );
        // A link planted at the path is never followed.
        std::fs::remove_file(&path).unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, r#"{"v":1,"nonces":{}}"#).unwrap();
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        let (_, note) = CommandNonces::load(path, UnixMillis(NOW));
        assert_eq!(note, Some(LoadNote::Corrupt));
    }

    #[test]
    fn a_full_set_refuses_and_an_unsaved_nonce_is_refused_but_held() {
        let mut set = CommandNonces::in_memory();
        for i in 0..COMMAND_NONCES_MAX {
            set.remember(&format!("n{i}"), ts(NOW), UnixMillis(NOW))
                .unwrap();
        }
        assert_eq!(
            set.remember("one-more", ts(NOW), UnixMillis(NOW + 1)),
            Err(NonceRefusal::Full)
        );
        assert_eq!(
            set.remember("n0", ts(NOW), UnixMillis(NOW + 1)),
            Err(NonceRefusal::Seen),
            "no live nonce was forgotten"
        );
        // Unwritable: the folder the file would go in is a regular file.
        let dir = TestDir::new("cmd-nonces-ro");
        std::fs::write(dir.path().join("blocked"), "").unwrap();
        let (mut set, _) = CommandNonces::load(
            dir.path().join("blocked/command-nonces.json"),
            UnixMillis(NOW),
        );
        assert_eq!(
            set.remember("n", ts(NOW), UnixMillis(NOW)),
            Err(NonceRefusal::Unsaved)
        );
        assert_eq!(
            set.remember("n", ts(NOW), UnixMillis(NOW)),
            Err(NonceRefusal::Seen)
        );
    }
}
