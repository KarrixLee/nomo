//! Read → change → write of an agent's OWN JSON file (Cursor's `hooks.json`, Devin's `config.json`,
//! Antigravity's `hooks.json`), shared by the three installers (NOM-340; `readHooks`/`updateHooks` in
//! cursor-install.mjs, `readConfig`/`updateConfig` in devin-install.mjs, `readHooks`/`update` in
//! antigravity-install.mjs).
//!
//! The file is the user's, not ours, so:
//! - unparseable, not an object, a dangling symlink, not a regular file, hard-linked, or in a folder we cannot
//!   write → refuse, write nothing, say why;
//! - through a live symlink, never over it (a dotfiles-managed file stays a link to the same file);
//! - a file that already says what we want (compared as DATA) is not rewritten at all, so it keeps its owner's
//!   formatting; otherwise it is re-serialised as `JSON.stringify(doc, null, 2)` + newline;
//! - written to `<target>.<pid>.tmp` with the original's exact mode and renamed, so a crash never leaves half a
//!   file; the file is re-read just before the rename and the change re-applied if another tool wrote it in
//!   between (lost updates).
//!
//! `serde_json::Value` (not a struct, RUST-STYLE 3): the file is open by nature. Every key we do not know
//! must survive with its data and its position, which only an ordered open map can promise.
//!
//! ponytail: optimistic, not locked. A write landing between the re-read and the rename is still lost; none of
//! these agents defines a lock for its file.

use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::Path;

use serde_json::Value;

use crate::base::fsx;
use crate::base::json::{JsonObject, parse_object, to_js_json, to_js_json_pretty};
use crate::base::paths::process_env;

/// How one installer treats its file. The messages are the old scripts' own words.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one independent rule of one installer's file, set once in a literal; a state machine would hide them"
)]
pub struct Policy {
    /// The document a missing file reads as.
    pub missing: fn() -> Value,
    /// After `<path> is a symlink whose target does not exist — `.
    pub dangling: &'static str,
    /// Refuse a file with more than one hard link (a rename would detach it from its other names): the text
    /// after `<path> has <n> hard links — replacing it would detach it from its other name(s); `. `None`:
    /// not checked (Antigravity's installer never did).
    pub hard_links: Option<&'static str>,
    /// Refuse when the target's folder is not writable (Cursor, Devin).
    pub check_writable: bool,
    /// A file holding only whitespace reads as `{}` and is always rewritten (Antigravity).
    pub blank_is_empty: bool,
    /// A file that is JSON only once comments and trailing commas are stripped (JSONC) is accepted, and its
    /// original kept at `<path>.nomo-backup` when it is rewritten (Devin).
    pub jsonc: bool,
    /// The mode of a file created where none was (`None`: the umask default).
    pub new_file_mode: Option<u32>,
    /// Create a missing parent folder, owner-only (Devin); otherwise a missing folder fails the write.
    pub create_parent: bool,
    /// Attempts before "kept changing" (1: the change is written once, no re-read).
    pub attempts: u32,
    /// Shape checks past "is an object", as refusals (`hooks` must be an object, …).
    pub validate: fn(&str, &JsonObject) -> Result<(), String>,
    /// TEST SEAM (`<dir>`): attempt n writes `<dir>/attempt-<n>`, then blocks reading the FIFO `<dir>/go-<n>`
    /// until the test writes a byte into it. A developer's build only (`DEV_BUILD`): a release ignores it.
    pub gate_env: Option<&'static str>,
}

/// Why the file was not written.
#[derive(Debug)]
pub enum Failure {
    /// A refusal, said as is: nothing was changed.
    Refused(String),
    /// Something the checks did not predict (a race, a full disk, the change's own error): the caller says
    /// `could not finish — <text>`.
    Unexpected(String),
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Self::Unexpected(e.to_string())
    }
}

/// What a write did.
#[derive(Debug, Default)]
pub struct Outcome {
    pub wrote: bool,
    /// Where a commented (JSONC) original was copied before it was replaced.
    pub backup: Option<String>,
}

/// The file as read: the parsed document and everything a write must reproduce.
struct Read {
    doc: Value,
    /// The text it came from (`None`: no file).
    before: Option<String>,
    /// The document as `JSON.stringify` wrote it, for the "already says what we want" test (`None`: a missing or
    /// blank file, which is always written).
    before_json: Option<String>,
    target: String,
    mode: Option<u32>,
    links: u64,
    jsonc: bool,
}

fn refused(text: String) -> Failure {
    Failure::Refused(text)
}

/// The file (or the folder) can be written: `access(W_OK)`, plus `X_OK` for a folder.
pub fn writable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use rustix::fs::Access;
        use std::os::unix::ffi::OsStrExt as _;
        let is_dir = fs::metadata(path).is_ok_and(|m| m.is_dir());
        let wanted = if is_dir {
            Access::WRITE_OK | Access::EXEC_OK
        } else {
            Access::WRITE_OK
        };
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .is_ok_and(|c| rustix::fs::access(c.as_c_str(), wanted).is_ok())
    }
    #[cfg(windows)]
    {
        fs::metadata(path).is_ok_and(|m| !m.permissions().readonly())
    }
}

#[cfg(unix)]
fn mode_and_links(meta: &fs::Metadata) -> (Option<u32>, u64) {
    use std::os::unix::fs::MetadataExt as _;
    (Some(meta.mode() & 0o7777), meta.nlink())
}

#[cfg(windows)]
fn mode_and_links(_meta: &fs::Metadata) -> (Option<u32>, u64) {
    (None, 1)
}

/// The text of `path`, or `None` when it cannot be read (`currentText`).
fn current_text(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// [`current_text`] for the first read, where a failure is the answer (permission denied, a folder),
/// never "not valid JSON".
fn read_text_or_say(path: &Path) -> std::io::Result<String> {
    fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `JSON.parse` that must give an object, with the refusal's words: `not valid JSON (<why>)` or `not a JSON
/// object`.
fn parse(text: &str, jsonc: bool) -> Result<(JsonObject, bool), ParseError> {
    if let Some(doc) = parse_object(text) {
        return Ok((doc, false));
    }
    match serde_json::from_str::<Value>(text) {
        Ok(_) => Err(ParseError::NotObject),
        Err(first) => {
            if jsonc {
                let stripped = strip_jsonc(text).0;
                if let Some(doc) = parse_object(&stripped) {
                    return Ok((doc, true));
                }
                return Err(match serde_json::from_str::<Value>(&stripped) {
                    Ok(_) => ParseError::NotObject,
                    Err(e) => ParseError::Invalid(e.to_string()),
                });
            }
            Err(ParseError::Invalid(first.to_string()))
        }
    }
}

enum ParseError {
    Invalid(String),
    NotObject,
}

fn read(path: &str, policy: &Policy) -> Result<Read, Failure> {
    let p = Path::new(path);
    let Ok(link) = fs::symlink_metadata(p) else {
        return Ok(Read {
            doc: (policy.missing)(),
            before: None,
            before_json: None,
            target: path.to_owned(),
            mode: None,
            links: 1,
            jsonc: false,
        });
    };
    if link.file_type().is_symlink() && fs::metadata(p).is_err() {
        return Err(refused(format!(
            "{path} is a symlink whose target does not exist — {}",
            policy.dangling
        )));
    }
    let target = fs::canonicalize(p)?.to_string_lossy().into_owned();
    let info = fs::metadata(&target)?;
    if !info.is_file() {
        return Err(refused(format!(
            "{path} is not a regular file — nothing was changed"
        )));
    }
    let before = read_text_or_say(Path::new(&target))
        .map_err(|e| refused(format!("could not read {path}: {e} — nothing was changed")))?;
    let (mode, links) = mode_and_links(&info);
    let blank = policy.blank_is_empty && before.trim().is_empty();
    let (doc, jsonc) = if blank {
        (JsonObject::new(), false)
    } else {
        match parse(&before, policy.jsonc) {
            Ok(parsed) => parsed,
            Err(ParseError::Invalid(why)) => {
                return Err(refused(format!(
                    "{path} is not valid JSON ({why}) — fix or move it, nothing was changed"
                )));
            }
            Err(ParseError::NotObject) => {
                return Err(refused(format!(
                    "{path} is not a JSON object — nothing was changed"
                )));
            }
        }
    };
    (policy.validate)(path, &doc).map_err(Failure::Refused)?;
    let before_json = if blank {
        None
    } else {
        Some(to_js_json(&doc).map_err(|e| Failure::Unexpected(e.to_string()))?)
    };
    Ok(Read {
        doc: Value::Object(doc),
        before: Some(before),
        before_json,
        target,
        mode,
        links,
        jsonc,
    })
}

/// Read → `change` → write, or nothing when the data already says what we want. `change` edits the document
/// in place; its `Err` is reported as unexpected (`could not finish — …`), nothing written.
///
/// # Errors
///
/// A [`Failure`]: every refusal happens before anything is written.
pub fn update(
    path: &str,
    policy: &Policy,
    mut change: impl FnMut(&mut Value) -> Result<(), String>,
) -> Result<Outcome, Failure> {
    for attempt in 0..policy.attempts {
        let mut read = read(path, policy)?;
        change(&mut read.doc).map_err(Failure::Unexpected)?;
        let after = to_js_json(&read.doc).map_err(|e| Failure::Unexpected(e.to_string()))?;
        if read.before_json.as_deref() == Some(after.as_str()) {
            return Ok(Outcome::default());
        }
        if let Some(why) = policy.hard_links.filter(|_| read.links > 1) {
            return Err(refused(format!(
                "{path} has {} hard links — replacing it would detach it from its other name(s); {why}",
                read.links
            )));
        }
        let target = Path::new(&read.target);
        let dir = target.parent().unwrap_or_else(|| Path::new("/"));
        if policy.create_parent && fs::metadata(dir).is_err() {
            fsx::create_private_dir_all(dir)?;
        }
        if policy.check_writable && !writable(dir) {
            return Err(refused(format!(
                "{} is not writable — cannot update {path}, nothing was changed",
                dir.display()
            )));
        }
        let text = to_js_json_pretty(&read.doc).map_err(|e| Failure::Unexpected(e.to_string()))?;
        let tmp = format!("{}.{}.tmp", read.target, std::process::id());
        let result = write_attempt(policy, &read, &tmp, &text, attempt, path);
        // Gone after a successful rename (NotFound); after a failure the attempt's own error is the one to
        // report, and a stray `<file>.<pid>.tmp` beside it is harmless.
        let _ = fs::remove_file(&tmp);
        if let Some(outcome) = result? {
            return Ok(outcome);
        }
    }
    Err(refused(format!(
        "{path} kept changing while it was being updated (is another tool rewriting it?) — re-run"
    )))
}

/// One attempt's temp file, seams, re-read and rename. `None`: the file changed under us, try again.
fn write_attempt(
    policy: &Policy,
    read: &Read,
    tmp: &str,
    text: &str,
    attempt: u32,
    path: &str,
) -> Result<Option<Outcome>, Failure> {
    let mode = read.mode.or(policy.new_file_mode);
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    fsx::refuse_links(&mut options);
    if let Some(m) = mode {
        fsx::new_file_mode(&mut options, m)?;
    }
    let mut file = options.open(tmp)?;
    file.write_all(text.as_bytes())?;
    file.write_all(b"\n")?;
    drop(file);
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt as _;
        // Exactly the original's bits, whatever the umask.
        fs::set_permissions(tmp, fs::Permissions::from_mode(m))?;
    }
    if let Some(dir) = policy
        .gate_env
        .filter(|_| crate::hook::shim_upkeep::DEV_BUILD || cfg!(test))
        .and_then(process_env)
        .filter(|d| !d.is_empty())
    {
        test_gate(Path::new(&dir), attempt);
    }
    let target = Path::new(&read.target);
    if current_text(target) != read.before {
        return Ok(None);
    }
    let mut backup = None;
    if read.jsonc {
        let at = format!("{path}.nomo-backup");
        fs::copy(target, &at)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let m = read.mode.or(policy.new_file_mode).unwrap_or(0o600);
            fs::set_permissions(&at, fs::Permissions::from_mode(m))?;
        }
        backup = Some(at);
    }
    fs::rename(tmp, target)?;
    Ok(Some(Outcome {
        wrote: true,
        backup,
    }))
}

/// See [`Policy::gate_env`].
fn test_gate(dir: &Path, attempt: u32) {
    // A test seam: a marker that cannot be written only makes the test's own wait fail.
    let _ = fs::write(dir.join(format!("attempt-{attempt}")), "");
    // `go-<n>` is a FIFO the test made: opening it for reading blocks until the test opens it to write, and
    // the one-byte read until the test's byte arrives (no timer, no polling). Never wait for EOF: on macOS a
    // writer that opens and closes before this open has woken can leave the read blocked forever with no
    // writer left (NOM-387). No FIFO there, no wait. Any error is the test's business.
    if let Ok(mut go) = fs::File::open(dir.join(format!("go-{attempt}"))) {
        let _ = go.read(&mut [0_u8; 1]);
    }
}

/// JSONC → JSON (`stripJsonc`): drops `//` and `/* */` comments, then trailing commas, never inside strings.
/// The bool is true when anything was dropped.
pub fn strip_jsonc(text: &str) -> (String, bool) {
    let mut changed = false;
    let no_comments = scan(text, &mut changed, |src, i| {
        if src.get(i) != Some(&b'/') {
            return None;
        }
        match src.get(i + 1) {
            Some(b'/') => {
                let nl = find(src, i, b"\n").unwrap_or(src.len());
                Some(("\n", nl))
            }
            Some(b'*') => {
                let end = find(src, i + 2, b"*/").map_or(src.len(), |e| e + 1);
                Some((" ", end))
            }
            _ => None,
        }
    });
    let json = scan(&no_comments, &mut changed, |src, i| {
        if src.get(i) != Some(&b',') {
            return None;
        }
        let next = src
            .get(i + 1..)?
            .iter()
            .find(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c));
        matches!(next, Some(b'}' | b']')).then_some(("", i))
    });
    (json, changed)
}

fn find(src: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    src.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// One string-aware pass: `drop(src, i)` says what replaces the text from `i` to its `to` (inclusive), or
/// `None` to keep the byte. Works on bytes: every byte the rules look at is ASCII, so cutting there never
/// splits a character.
fn scan(
    text: &str,
    changed: &mut bool,
    drop: impl Fn(&[u8], usize) -> Option<(&'static str, usize)>,
) -> String {
    let src = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(src.len());
    let mut i = 0;
    while let Some(&b) = src.get(i) {
        if b == b'"' {
            let mut j = i + 1;
            while let Some(&c) = src.get(j) {
                if c == b'"' {
                    break;
                }
                j += if c == b'\\' { 2 } else { 1 };
            }
            out.extend_from_slice(
                src.get(i..=j.min(src.len().saturating_sub(1)))
                    .unwrap_or_default(),
            );
            i = j + 1;
            continue;
        }
        if let Some((keep, to)) = drop(src, i) {
            *changed = true;
            out.extend_from_slice(keep.as_bytes());
            i = to + 1;
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file that cannot be read says so (the OS reason), never "not valid JSON".
    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_is_named_as_unreadable() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::base::fsx::testdir::TestDir::new("jsonfile-unreadable");
        let file = dir.path().join("hooks.json");
        assert!(fs::write(&file, "{}").is_ok());
        assert!(fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).is_ok());
        let policy = Policy {
            missing: || Value::Object(JsonObject::new()),
            dangling: "nothing was changed",
            hard_links: None,
            check_writable: false,
            blank_is_empty: false,
            jsonc: false,
            new_file_mode: None,
            create_parent: false,
            attempts: 1,
            validate: |_, _| Ok(()),
            gate_env: None,
        };
        let path = file.to_string_lossy().into_owned();
        let got = update(&path, &policy, |_| Ok(()));
        let _ = fs::set_permissions(&file, fs::Permissions::from_mode(0o600));
        match got {
            Err(Failure::Refused(why)) => {
                assert!(
                    why.starts_with(&format!("could not read {path}: ")),
                    "{why}"
                );
                assert!(!why.contains("not valid JSON"), "{why}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn jsonc_comments_and_trailing_commas_go_but_never_inside_strings() {
        let (json, changed) =
            strip_jsonc("{\n  // a note\n  \"a\": \"x//y,}\", /* block */ \"b\": [1, 2,],\n}\n");
        assert!(changed);
        let v: Value = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(v["a"], "x//y,}");
        assert_eq!(v["b"], serde_json::json!([1, 2]));
        // (cursor/devin-install.test.ts, NOM-340) URLs and comment look-alikes inside strings stay; nested
        // trailing commas go.
        let (json, changed) = strip_jsonc(
            "{\"u\": \"http://x//y /* no */\", \"a\": [1, 2,], // c\n \"b\": {\"c\": \"q\\\"//\",},}",
        );
        assert!(changed);
        let v: Value = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(
            v,
            serde_json::json!({ "u": "http://x//y /* no */", "a": [1, 2], "b": { "c": "q\"//" } })
        );
        let (same, changed) = strip_jsonc("{\"a\": \"\\\"//\"}");
        assert!(!changed);
        assert_eq!(same, "{\"a\": \"\\\"//\"}");
    }

    #[test]
    fn an_unterminated_comment_runs_to_the_end() {
        assert_eq!(strip_jsonc("{} /* open").0, "{}  ");
        assert_eq!(strip_jsonc("{} // tail").0, "{} \n");
    }
}
