//! The Antigravity usage adapter (NOM-308; no TypeScript original): Google's own CLI, `agy usage --json`
//! (agy 1.5.22 or newer, owner decision 1: no `agy -p /usage` fallback), run in the collector's sandbox and
//! read into groups of buckets. Bucket ids pass through raw: the app maps them exactly as its in-app reader
//! does (`Shared/GeminiAuthCore.swift` `parseQuotaSummaries`), so both sources render the same. The CLI
//! names no account, and the desktop app's local server is never read (owner decision 2), so no `acct`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::sandbox::{ChildSpec, Note, Output, RunError, run_sandboxed};
use super::{BinId, Bucket, Group, Read, ReadState, VersionCache, Why, bounded_str};
use crate::agents::Agent;
use crate::base::json::{LenientNumber, LenientStr};
use crate::base::paths::StatePaths;
use crate::base::program::is_executable_file;

/// The first agy with `usage --json`.
pub const MIN_VERSION: Version = Version(1, 5, 22);
/// `agy usage --json` measured 4.8 s on the owner's Mac (a network call to Google); 90 s is the ceiling.
pub const USAGE_TIMEOUT: Duration = Duration::from_secs(90);
/// `agy --version` answers in about 0.1 s.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(3);
/// Auto-update off (agy reads only the lowercase `true`; `1` is ignored), and no browser for a sign-in
/// flow a background read must never start.
#[cfg(unix)]
const AGY_ENV: [(&str, &str); 2] = [
    ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
    ("BROWSER", "/usr/bin/false"),
];
/// Windows: auto-update off. No `BROWSER`: agy there opens no browser for `usage`, signed out it only
/// prints the sign-in line (measured on agy 1.5.25, NOM-330).
#[cfg(windows)]
const AGY_ENV: [(&str, &str); 1] = [("AGY_CLI_DISABLE_AUTO_UPDATE", "true")];
/// At most this many groups, buckets per group and buckets in all (the blob's bounds).
pub const GROUPS_MAX: usize = 8;
pub const BUCKETS_PER_GROUP_MAX: usize = 16;
pub const BUCKETS_MAX: usize = 32;
/// Conversation folders listed per app when asking "was Antigravity used lately?".
const USED_SCAN_MAX: usize = 4096;

/// A dotted `major.minor.patch` version, compared numerically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

/// The agy to run: [`find_program`](crate::base::program::find_program)'s search, as the reply feature runs it
/// (`inbox::agy_binary`). On Unix that is absolute `PATH` entries, then `~/.local/bin` (where agy's installer
/// puts it) and the other install folders. On Windows it is `agy.exe` on an absolute `PATH` entry, then
/// `%LOCALAPPDATA%\agy\bin\agy.exe` (where Google's installer puts it; it adds that folder to the user's
/// `PATH`, but a helper started before the install has the old one). `NOMO_AGY_BIN` (test seam, absolute
/// only, dev builds only: [`agy_seam`](crate::agents::antigravity::inbox::agy_seam)) replaces the whole
/// search, so a test never reaches a real agy. `None` when none is a program file ([`is_executable_file`]).
pub fn locate(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let seam = crate::agents::antigravity::inbox::agy_seam(env).is_some();
    std::iter::once(crate::agents::antigravity::inbox::agy_binary(env))
        .chain(installer_dir(env).filter(|_| !seam))
        .find(|p| p.is_absolute() && is_executable_file(p))
}

/// Unix: none beyond `find_program`'s own install folders.
#[cfg(unix)]
fn installer_dir(_env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn installer_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    env("LOCALAPPDATA").map(|local| Path::new(&local).join(r"agy\bin\agy.exe"))
}

/// The version `agy --version` printed: the first word that reads as `x.y.z` (a leading `v` allowed).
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

/// One read: find agy, check its version (cached per binary in `cache`), then `agy usage --json`.
pub async fn read(
    cache: &mut VersionCache,
    tmp: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    note: &dyn Fn(Note),
) -> Read {
    let Some((bin, id)) = locate(env).and_then(|bin| BinId::of(&bin).map(|id| (bin, id))) else {
        *cache = VersionCache::default();
        return Read::failed(ReadState::NotInstalled, None, None);
    };
    let ver = if let Some(ver) = cache.version_for(&id) {
        ver.to_owned()
    } else {
        let spec = ChildSpec {
            program: &bin,
            args: &["--version"],
            env: &AGY_ENV,
            timeout: VERSION_TIMEOUT,
        };
        let printed = match run_sandboxed(&spec, tmp, env, note).await {
            Ok(out) if out.code == Some(0) => out.stdout,
            Ok(_) => return Read::failed(ReadState::Error, Some(Why::Exit), None),
            Err(e) => return Read::failed(ReadState::Error, Some(run_why(e)), None),
        };
        let text = String::from_utf8_lossy(&printed);
        let Some((_, ver)) = parse_version(&text) else {
            return Read::failed(ReadState::Error, Some(Why::BadJson), None);
        };
        let ver = bounded_str(ver);
        // Cloned on purpose: the cache keeps it across reads and the reading carries it (a few bytes).
        *cache = VersionCache {
            bin: Some(id),
            ver: Some(ver.clone()),
        };
        ver
    };
    if parse_version(&ver).is_none_or(|(v, _)| v < MIN_VERSION) {
        return Read::failed(ReadState::TooOld, None, Some(ver));
    }
    let spec = ChildSpec {
        program: &bin,
        args: &["usage", "--json"],
        env: &AGY_ENV,
        timeout: USAGE_TIMEOUT,
    };
    let mut read = classify(run_sandboxed(&spec, tmp, env, note).await);
    read.ver = Some(ver);
    read
}

/// The short code of a run that gave no output.
fn run_why(e: RunError) -> Why {
    match e {
        RunError::Spawn(_) => Why::Spawn,
        RunError::Timeout => Why::Timeout,
        RunError::TooLarge => Why::TooLarge,
        RunError::Io => Why::Exit,
    }
}

/// What a `usage --json` run means. Signed out, agy exits 1 with nothing on stdout and "Please sign in to
/// view account usage" on stderr (measured, agy 1.5.22).
pub fn classify(result: Result<Output, RunError>) -> Read {
    let out = match result {
        Ok(out) => out,
        Err(RunError::Spawn(std::io::ErrorKind::NotFound)) => {
            return Read::failed(ReadState::NotInstalled, None, None);
        }
        Err(e) => return Read::failed(ReadState::Error, Some(run_why(e)), None),
    };
    let asks_sign_in = || {
        [&out.stderr, &out.stdout].iter().any(|text| {
            let text = String::from_utf8_lossy(text).to_ascii_lowercase();
            text.contains("sign in") || text.contains("signed in") || text.contains("log in")
        })
    };
    if out.code != Some(0) {
        let state = if asks_sign_in() {
            ReadState::SignedOut
        } else {
            ReadState::Error
        };
        let why = (state == ReadState::Error).then_some(Why::Exit);
        return Read::failed(state, why, None);
    }
    match parse_usage(&out.stdout) {
        Ok(groups) => Read::ok(groups),
        Err(Why::Status) if asks_sign_in() => Read::failed(ReadState::SignedOut, None, None),
        Err(why) => Read::failed(ReadState::Error, Some(why), None),
    }
}

/// `agy usage --json`'s answer: `{status:"SUCCESS", command:{name:"usage", data:{groups:[{name,
/// buckets:[{id, name, window, remaining_fraction, reset_time}]}]}}, …}`. Hostile-input rules: every field
/// is read leniently (a wrong type is "absent", never a failed document), one bad group or bucket is
/// dropped alone, the counts and strings are capped, and only a fraction in 0…1 is kept. Unknown groups
/// and bucket ids pass through untouched.
///
/// # Errors
///
/// [`Why::BadJson`] when the text is not that shape at all, [`Why::Status`] when agy did not report
/// `SUCCESS`.
pub fn parse_usage(stdout: &[u8]) -> Result<Vec<Group>, Why> {
    #[derive(Deserialize)]
    struct Answer<'a> {
        #[serde(borrow, default)]
        status: LenientStr<'a>,
        #[serde(borrow, default)]
        command: Option<Command<'a>>,
    }
    #[derive(Deserialize)]
    struct Command<'a> {
        #[serde(borrow, default)]
        data: Option<Data<'a>>,
    }
    #[derive(Deserialize)]
    struct Data<'a> {
        #[serde(borrow, default)]
        groups: Option<Vec<&'a RawValue>>,
    }
    let answer: Answer<'_> = serde_json::from_slice(stdout).map_err(|_| Why::BadJson)?;
    if answer.status.get() != Some("SUCCESS") {
        return Err(Why::Status);
    }
    let raw_groups = answer
        .command
        .and_then(|c| c.data)
        .and_then(|d| d.groups)
        .unwrap_or_default();
    let mut groups = Vec::new();
    let mut buckets_left = BUCKETS_MAX;
    for raw in raw_groups {
        if groups.len() >= GROUPS_MAX || buckets_left == 0 {
            break;
        }
        if let Some(group) = parse_group(raw, &mut buckets_left) {
            groups.push(group);
        }
    }
    Ok(groups)
}

/// One group, or `None` when it is not an object or holds no usable bucket.
fn parse_group(raw: &RawValue, buckets_left: &mut usize) -> Option<Group> {
    #[derive(Deserialize)]
    struct RawGroup<'a> {
        #[serde(borrow, default)]
        name: LenientStr<'a>,
        #[serde(borrow, default)]
        buckets: Option<Vec<&'a RawValue>>,
    }
    let group: RawGroup<'_> = serde_json::from_str(raw.get()).ok()?;
    let mut buckets = Vec::new();
    for raw in group.buckets.unwrap_or_default() {
        if buckets.len() >= BUCKETS_PER_GROUP_MAX || *buckets_left == 0 {
            break;
        }
        if let Some(bucket) = parse_bucket(raw) {
            buckets.push(bucket);
            *buckets_left -= 1;
        }
    }
    (!buckets.is_empty()).then(|| Group {
        name: bounded_str(group.name.get().unwrap_or_default()),
        buckets,
    })
}

/// One bucket, or `None` when it is not an object or has no id.
fn parse_bucket(raw: &RawValue) -> Option<Bucket> {
    #[derive(Deserialize)]
    struct RawBucket<'a> {
        #[serde(borrow, default)]
        id: LenientStr<'a>,
        #[serde(borrow, default)]
        name: LenientStr<'a>,
        #[serde(borrow, default)]
        window: LenientStr<'a>,
        #[serde(default)]
        remaining_fraction: LenientNumber,
        #[serde(borrow, default)]
        reset_time: LenientStr<'a>,
    }
    let b: RawBucket<'_> = serde_json::from_str(raw.get()).ok()?;
    let text = |s: &LenientStr<'_>| s.non_empty().map(bounded_str);
    Some(Bucket {
        id: text(&b.id)?,
        window: text(&b.window),
        left: b.remaining_fraction.0.filter(|f| (0.0..=1.0).contains(f)),
        resets: text(&b.reset_time),
        name: text(&b.name),
    })
}

/// When Antigravity was last used, as epoch ms: the newest of its hook stamp (`last-hook-antigravity`) and
/// the conversation databases themselves (`<uuid>.db`, the files the activity scan reads), by mtime. Stat
/// calls only, at most [`USED_SCAN_MAX`] entries per folder; links are not followed.
///
/// NOTHING OUR OWN READS TOUCH. On macOS (8 Dec) one `agy usage --json` from the collector bumped the
/// `conversations` folders' own mtimes (the CLI's and the app's) and left `<uuid>.db-wal` / `-shm` beside
/// the app's databases, as SQLite readers do; `conversation_summaries.db` beside the folder changed too.
/// Counting any of those made every read look like use, so an idle user was read every 15 minutes instead
/// of every 3 hours. The `.db` files only change when a conversation is written.
pub fn last_used(paths: &StatePaths, home: &str) -> Option<i64> {
    let mut newest = mtime_ms(&paths.last_hook(Agent::Antigravity));
    for app in crate::activity::antigravity::AG_APPS {
        let dir = Path::new(home)
            .join(".gemini")
            .join(app)
            .join("conversations");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten().take(USED_SCAN_MAX) {
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(crate::activity::antigravity::conversation_uuid)
                .is_none()
            {
                continue;
            }
            // `DirEntry::metadata` does not follow a link.
            newest = newest.max(
                entry
                    .metadata()
                    .ok()
                    .and_then(|m| system_ms(m.modified().ok()?)),
            );
        }
    }
    newest
}

/// When the `agy` CLI was last launched, as epoch ms: the mtime of its log folder, which gains a
/// `cli-<time>.log` on every launch (seen on macOS: `agy usage --json` from the collector writes one too,
/// but always before that read's `checked`). Signing in means launching the CLI, so this is the sign-in
/// signal. The IDE's and app's folders (`antigravity`, `antigravity-ide`) are not looked at: using them
/// says nothing about the CLI's sign-in. One stat.
pub fn cli_launched_at(home: &str) -> Option<i64> {
    mtime_ms(
        &Path::new(home)
            .join(".gemini")
            .join("antigravity-cli")
            .join("log"),
    )
}

fn mtime_ms(path: &Path) -> Option<i64> {
    system_ms(std::fs::symlink_metadata(path).ok()?.modified().ok()?)
}

/// A file time as epoch ms (`None` before 1970).
pub fn system_ms(t: std::time::SystemTime) -> Option<i64> {
    let since = t.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded on the owner's Mac (agy 1.5.22, 2026-12-07); it holds no account data.
    const RECORDED: &str = include_str!("../../tests/fixtures/agy-usage-1.5.22.json");

    fn out(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            code: Some(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn the_recorded_answer_reads_as_one_weekly_gemini_bucket() {
        let read = classify(Ok(out(0, RECORDED, "")));
        assert_eq!(read.state, ReadState::Ok);
        assert_eq!(read.why, None);
        assert_eq!(
            read.groups,
            vec![Group {
                name: "Gemini Models".to_owned(),
                buckets: vec![Bucket {
                    id: "gemini-weekly".to_owned(),
                    window: Some("weekly".to_owned()),
                    left: Some(1.0),
                    resets: Some("2026-12-13T19:13:39Z".to_owned()),
                    name: Some("Weekly Limit Remaining".to_owned()),
                }],
            }]
        );
    }

    /// The ids the app's `GeminiAuthCore.parseQuotaSummaries` keys on reach it byte for byte, alongside any
    /// id it does not know (the app decides what to show): this test fails if the engine ever renames,
    /// normalises or drops one.
    #[test]
    fn bucket_ids_pass_through_exactly_as_the_app_maps_them() {
        let ids = [
            "gemini-5h",
            "gemini-weekly",
            "3p-5h",
            "3p-weekly",
            "gemini-argon-5h",
            "gemini-argon-weekly",
            "brand-new-bucket",
        ];
        let buckets: Vec<String> = ids
            .iter()
            .map(|id| format!(r#"{{"id":"{id}","window":"weekly","remaining_fraction":0.25}}"#))
            .collect();
        let text = format!(
            r#"{{"status":"SUCCESS","command":{{"name":"usage","data":{{"groups":[{{"name":"G","buckets":[{}]}},{{"name":"Gemini 4 Argon","buckets":[{{"id":"x","remaining_fraction":0}}]}}]}}}}}}"#,
            buckets.join(",")
        );
        let groups = parse_usage(text.as_bytes()).unwrap();
        let got: Vec<&str> = groups
            .iter()
            .flat_map(|g| g.buckets.iter().map(|b| b.id.as_str()))
            .collect();
        assert_eq!(got, [ids.as_slice(), &["x"]].concat());
        assert_eq!(
            groups.get(1).map(|g| g.name.as_str()),
            Some("Gemini 4 Argon")
        );
        assert_eq!(
            groups
                .get(1)
                .and_then(|g| g.buckets.first())
                .and_then(|b| b.left),
            Some(0.0),
            "an integer 0 is a fraction"
        );
    }

    #[test]
    fn bad_groups_and_buckets_are_dropped_alone_and_counts_are_capped() {
        let many: Vec<String> = (0..40)
            .map(|i| {
                format!(
                    r#"{{"id":"b{i}","remaining_fraction":{}}}"#,
                    f64::from(i) / 40.0
                )
            })
            .collect();
        let text = format!(
            r#"{{"status":"SUCCESS","command":{{"data":{{"groups":[
                "not an object", {{"buckets":"nope"}}, {{"name":7,"buckets":[1,{{"name":"no id"}},
                {{"id":"ok","remaining_fraction":1.5,"reset_time":3,"window":["w"]}}]}},
                {{"name":"many","buckets":[{}]}}]}}}}}}"#,
            many.join(",")
        );
        let groups = parse_usage(text.as_bytes()).unwrap();
        let first = groups.first().unwrap();
        assert_eq!(first.name, "", "a non-string name reads as empty");
        assert_eq!(
            first.buckets,
            vec![Bucket {
                id: "ok".to_owned(),
                window: None,
                left: None,
                resets: None,
                name: None,
            }],
            "out-of-range fraction and wrong types are absent"
        );
        assert_eq!(
            groups.get(1).map(|g| g.buckets.len()),
            Some(BUCKETS_PER_GROUP_MAX)
        );
        let long = format!(
            r#"{{"status":"SUCCESS","command":{{"data":{{"groups":[{{"name":"{}","buckets":[{{"id":"a"}}]}}]}}}}}}"#,
            "é".repeat(500)
        );
        let groups = parse_usage(long.as_bytes()).unwrap();
        assert_eq!(groups.first().map(|g| g.name.chars().count()), Some(64));
    }

    #[test]
    fn the_four_failure_states() {
        // Signed out (recorded, agy 1.5.22).
        let signed_out = classify(Ok(out(
            1,
            "",
            "Error: Please sign in to view account usage. Launch the CLI without arguments to sign in.\n",
        )));
        assert_eq!(
            (signed_out.state, signed_out.why),
            (ReadState::SignedOut, None)
        );
        // Not installed: the binary vanished between the lookup and the spawn.
        let missing = classify(Err(RunError::Spawn(std::io::ErrorKind::NotFound)));
        assert_eq!(missing.state, ReadState::NotInstalled);
        // Errors keep a short reason.
        for (result, why) in [
            (Err(RunError::Timeout), Why::Timeout),
            (Err(RunError::TooLarge), Why::TooLarge),
            (
                Err(RunError::Spawn(std::io::ErrorKind::PermissionDenied)),
                Why::Spawn,
            ),
            (Ok(out(2, "", "boom")), Why::Exit),
            (Ok(out(0, "not json", "")), Why::BadJson),
            (Ok(out(0, r#"{"status":"ERROR"}"#, "")), Why::Status),
        ] {
            let read = classify(result);
            assert_eq!((read.state, read.why), (ReadState::Error, Some(why)));
            assert_eq!(read.groups, Vec::<Group>::new());
        }
        // A non-success status that says why is a sign-in problem.
        let status = classify(Ok(out(
            0,
            r#"{"status":"ERROR","response":"please sign in"}"#,
            "",
        )));
        assert_eq!(status.state, ReadState::SignedOut);
    }

    #[test]
    fn the_version_gate() {
        assert_eq!(
            parse_version("1.5.22\n"),
            Some((Version(1, 5, 22), "1.5.22"))
        );
        assert_eq!(
            parse_version("agy version v1.10.0 (abc)").map(|v| v.0),
            Some(Version(1, 10, 0))
        );
        assert_eq!(parse_version("1.5"), None);
        assert_eq!(parse_version(""), None);
        assert!(
            Version(1, 5, 5) < MIN_VERSION,
            "Gemini.app's bundled agy is too old"
        );
        assert!(Version(1, 5, 21) < MIN_VERSION);
        assert!(Version(1, 5, 22) >= MIN_VERSION);
        assert!(Version(1, 10, 0) > MIN_VERSION, "numeric, not text, order");
        assert!(Version(2, 0, 0) > MIN_VERSION);
    }

    #[cfg(unix)]
    fn fake_agy(dir: &Path, version: &str, usage: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("agy");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo {version}; exit 0; }}\n\
                 [ \"$AGY_CLI_DISABLE_AUTO_UPDATE\" = true ] || exit 9\n{usage}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    fn env_for(bin: &Path) -> impl Fn(&str) -> Option<String> + '_ {
        move |k: &str| match k {
            "NOMO_AGY_BIN" => Some(bin.display().to_string()),
            "PATH" => Some("/usr/bin:/bin".to_owned()),
            _ => None,
        }
    }

    /// The whole read through a fake agy (`NOMO_AGY_BIN`): the version check runs once per binary, an old
    /// agy is never asked for usage, and auto-update is off for the real call.
    #[cfg(unix)] // Windows: running agy, not built yet
    #[tokio::test(flavor = "current_thread")]
    async fn a_read_through_a_fake_agy() {
        let dir = crate::base::fsx::testdir::TestDir::new("agy-usage-read");
        let tmp = dir.path().join("tmp");
        let recorded = dir.path().join("recorded.json");
        std::fs::write(&recorded, RECORDED).unwrap();
        let bin = fake_agy(dir.path(), "1.5.22", &format!("cat {}", recorded.display()));
        let mut cache = VersionCache::default();
        let read = read(&mut cache, &tmp, &env_for(&bin), &|_| {}).await;
        assert_eq!(
            (read.state, read.ver.as_deref()),
            (ReadState::Ok, Some("1.5.22"))
        );
        assert_eq!(cache.ver.as_deref(), Some("1.5.22"));
        assert!(cache.bin.is_some());

        let old = dir.path().join("old");
        std::fs::create_dir_all(&old).unwrap();
        let bin = fake_agy(&old, "1.5.5", "echo should-not-run; exit 3");
        let mut cache = VersionCache::default();
        let read = super::read(&mut cache, &tmp, &env_for(&bin), &|_| {}).await;
        assert_eq!(
            (read.state, read.ver.as_deref()),
            (ReadState::TooOld, Some("1.5.5"))
        );

        let mut cache = VersionCache::default();
        let none = |k: &str| match k {
            "NOMO_AGY_BIN" => Some("/nonexistent/agy".to_owned()),
            "HOME" => Some("/nonexistent".to_owned()),
            _ => None,
        };
        // The seam replaces the search: a real agy in a fallback folder is never reached.
        let read = super::read(&mut cache, &tmp, &none, &|_| {}).await;
        assert_eq!(read.state, ReadState::NotInstalled);
    }

    /// A hung `agy usage` is killed at the timeout and reaped, reported as an error, not a hang.
    #[cfg(unix)] // Windows: running agy, not built yet
    #[tokio::test(flavor = "current_thread", start_paused = false)]
    async fn a_hung_agy_is_an_error_after_the_timeout() {
        let dir = crate::base::fsx::testdir::TestDir::new("agy-usage-hang");
        let bin = fake_agy(dir.path(), "1.5.22", "sleep 60");
        let spec = ChildSpec {
            program: &bin,
            args: &["usage", "--json"],
            env: &AGY_ENV,
            timeout: Duration::from_millis(300),
        };
        let started = std::time::Instant::now();
        let read =
            classify(run_sandboxed(&spec, &dir.path().join("tmp"), &env_for(&bin), &|_| {}).await);
        assert_eq!(
            (read.state, read.why),
            (ReadState::Error, Some(Why::Timeout))
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// Windows: `agy.exe` on an absolute `PATH` entry first, then where Google's installer puts it
    /// (`%LOCALAPPDATA%\agy\bin`, measured on the owner's PC); a batch shim is never taken for it, and the
    /// seam replaces the search.
    #[cfg(windows)]
    #[test]
    fn locate_finds_the_installer_folder_and_path_on_windows() {
        let dir = crate::base::fsx::testdir::TestDir::new("agy-locate-win");
        let local = dir.path().join("local");
        let installed = local.join(r"agy\bin\agy.exe");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, "MZ").unwrap();
        let on_path = dir.path().join("onpath");
        std::fs::create_dir_all(&on_path).unwrap();
        std::fs::write(on_path.join("agy.cmd"), "@echo off").unwrap();
        let env = |path: String, seam: Option<String>| {
            let local = local.display().to_string();
            move |k: &str| match k {
                "LOCALAPPDATA" => Some(local.clone()),
                "PATH" => Some(path.clone()),
                "PATHEXT" => Some(".COM;.EXE;.BAT;.CMD".to_owned()),
                "NOMO_AGY_BIN" => seam.clone(),
                _ => None,
            }
        };
        let path = on_path.display().to_string();
        assert_eq!(locate(&env(path.clone(), None)), Some(installed));
        std::fs::write(on_path.join("agy.exe"), "MZ").unwrap();
        assert_eq!(
            locate(&env(path.clone(), None)),
            Some(on_path.join("agy.exe"))
        );
        let missing = dir.path().join("missing.exe").display().to_string();
        assert_eq!(locate(&env(path, Some(missing))), None);
    }

    /// Windows: a hung `agy usage` is killed at the timeout and reported as an error, not a hang.
    #[cfg(windows)]
    #[tokio::test(flavor = "current_thread")]
    async fn a_hung_agy_is_an_error_after_the_timeout() {
        let dir = crate::base::fsx::testdir::TestDir::new("agy-usage-hang");
        let root = std::env::var("SystemRoot").unwrap();
        let cmd = Path::new(&root).join(r"System32\cmd.exe");
        let hang = format!(r"{root}\System32\PING.EXE -n 60 127.0.0.1 >nul");
        let spec = ChildSpec {
            program: &cmd,
            args: &["/d", "/c", &hang],
            env: &AGY_ENV,
            timeout: Duration::from_millis(300),
        };
        let env = |k: &str| (k == "SystemRoot").then(|| root.clone());
        let started = std::time::Instant::now();
        let read = classify(run_sandboxed(&spec, &dir.path().join("tmp"), &env, &|_| {}).await);
        assert_eq!(
            (read.state, read.why),
            (ReadState::Error, Some(Why::Timeout))
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_cli_launch_is_its_log_folder_only() {
        let dir = crate::base::fsx::testdir::TestDir::new("agy-cli-launch");
        let home = dir.path().display().to_string();
        assert_eq!(cli_launched_at(&home), None);
        // IDE and app use (and the CLI's conversations) are not a CLI launch.
        for app in ["antigravity-ide", "antigravity", "antigravity-cli"] {
            let conv = dir.path().join(".gemini").join(app).join("conversations");
            std::fs::create_dir_all(&conv).unwrap();
            std::fs::write(conv.join("a.db"), "").unwrap();
        }
        assert_eq!(cli_launched_at(&home), None);
        let log = dir.path().join(".gemini/antigravity-cli/log");
        std::fs::create_dir_all(&log).unwrap();
        std::fs::write(log.join("cli-20261209_120000.log"), "").unwrap();
        let at = cli_launched_at(&home).unwrap();
        let now = system_ms(std::time::SystemTime::now()).unwrap();
        assert!((now - at).abs() < 60_000);
    }

    #[test]
    fn last_used_takes_the_newest_stamp() {
        let dir = crate::base::fsx::testdir::TestDir::new("agy-last-used");
        let paths = StatePaths::at(dir.path().join("state"));
        let home = dir.path().display().to_string();
        assert_eq!(last_used(&paths, &home), None);
        let conv = dir.path().join(".gemini/antigravity-cli/conversations");
        std::fs::create_dir_all(&conv).unwrap();
        std::fs::write(conv.join(format!("{UUID}.db")), "").unwrap();
        let used = last_used(&paths, &home).unwrap();
        let now = system_ms(std::time::SystemTime::now()).unwrap();
        assert!((now - used).abs() < 60_000);
    }

    const UUID: &str = "0b1c2d3e-4f50-6172-8394-a5b6c7d8e9f0";

    /// What one of our own reads leaves (macOS, 8 Dec) is not use; a new or written conversation is.
    #[test]
    fn our_own_read_is_not_use_a_conversation_is() {
        let dir = crate::base::fsx::testdir::TestDir::new("agy-last-used-own-read");
        let paths = StatePaths::at(dir.path().join("state"));
        let home = dir.path().display().to_string();
        let day_ago = std::time::SystemTime::now() - std::time::Duration::from_hours(24);
        let old_ms = system_ms(day_ago).unwrap();
        for app in crate::activity::antigravity::AG_APPS {
            let conv = dir.path().join(".gemini").join(app).join("conversations");
            std::fs::create_dir_all(&conv).unwrap();
            let db = std::fs::File::create(conv.join(format!("{UUID}.db"))).unwrap();
            db.set_modified(day_ago).unwrap();
        }
        assert_eq!(last_used(&paths, &home), Some(old_ms));

        // The read: SQLite's -wal/-shm beside each database, a temp file come and gone (the folders' own
        // mtimes move), the summaries database beside the folder rewritten, a non-conversation file.
        for app in crate::activity::antigravity::AG_APPS {
            let root = dir.path().join(".gemini").join(app);
            let conv = root.join("conversations");
            std::fs::write(conv.join(format!("{UUID}.db-wal")), "").unwrap();
            std::fs::write(conv.join(format!("{UUID}.db-shm")), "x").unwrap();
            std::fs::write(conv.join("tmp"), "").unwrap();
            std::fs::remove_file(conv.join("tmp")).unwrap();
            std::fs::write(conv.join("summary.pb"), "").unwrap();
            std::fs::write(root.join("conversation_summaries.db"), "").unwrap();
        }
        assert_eq!(last_used(&paths, &home), Some(old_ms), "our own read");

        // A new conversation in the app is use.
        let conv = dir.path().join(".gemini/antigravity/conversations");
        std::fs::write(conv.join("1b1c2d3e-4f50-6172-8394-a5b6c7d8e9f0.db"), "").unwrap();
        let now = system_ms(std::time::SystemTime::now()).unwrap();
        let used = last_used(&paths, &home).unwrap();
        assert!((now - used).abs() < 60_000, "a new conversation");
    }
}
