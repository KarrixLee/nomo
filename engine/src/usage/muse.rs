//! The Muse Code usage adapter: Meta's own CLI, `muse usage --json` (Muse Code 1.4.13 or newer), run in the
//! collector's sandbox. Muse reads its own sign-in inside its own process: Nomo never opens Muse's sign-in
//! file or the Keychain, and never talks to Meta itself.
//!
//! NO DATA IS NEVER 0% USED. Muse answers `allowance: null` with a reason when it has no numbers
//! (`server_sent_no_usage`, `no_usage`, `no_allowance`): that is an error with its own `why`, so the last good
//! numbers stay up with the time they are from. A limit without a percentage is left out.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::sandbox::{ChildSpec, Note, Output, RunError, run_sandboxed};
use super::tool::{Version, mtime_ms, parse_version, run_why};
use super::{BinId, Bucket, Group, Read, ReadState, VersionCache, Why, bounded_str, tool_version};
use crate::base::json::{LenientNumber, LenientStr};
use crate::base::paths::{EnvLookup, data_home, home_text};
use crate::base::program::{find_program, is_executable_file};

/// The first Muse Code with `usage --json`. An older one may take `usage` for a prompt and spend the
/// account's allowance on it, so it is never asked.
pub const MIN_VERSION: Version = Version(1, 4, 13);
/// `muse --version` answers in about 0.1 s, but the program is over 500 MB: the first start after an update
/// reads it from disk.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// `muse usage --json` takes about 2 s (measured, Muse Code 1.5.5). The other tools' reads wait behind it.
const USAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// What `muse --version` starts with. Other programs are named `muse` too (a music sequencer is).
const NAME: &str = "Muse Code ";
/// No self-update, and no sign-in flow or browser: a background read must start neither.
#[cfg(unix)]
const MUSE_ENV: [(&str, &str); 3] = [
    ("MUSE_NO_AUTO_UPDATE", "1"),
    ("MUSE_LOGIN", "0"),
    ("BROWSER", "/usr/bin/false"),
];
#[cfg(windows)]
const MUSE_ENV: [(&str, &str); 2] = [("MUSE_NO_AUTO_UPDATE", "1"), ("MUSE_LOGIN", "0")];
/// The answer's format this adapter reads.
const SCHEMA_VERSION: f64 = 1.0;
/// The `muse` command is a small launcher script; this file beside it names the version it starts.
const VERSION_FILE: &str = ".muse-version";

/// The muse to run: [`find_program`]'s search (absolute `PATH` entries, then the install folders, among them
/// `~/.local/bin`, where Muse's installer puts it). `NOMO_MUSE_BIN` (test seam, absolute only, dev builds
/// only, as `NOMO_AGY_BIN`) replaces the search, so a test never reaches a real muse.
pub fn locate(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    locate_in(env, crate::base::paths::SEAMS_HONOURED)
}

fn locate_in(env: &dyn Fn(&str) -> Option<String>, seam_honoured: bool) -> Option<PathBuf> {
    match env("NOMO_MUSE_BIN").filter(|_| seam_honoured) {
        Some(seam) => {
            Some(PathBuf::from(seam)).filter(|p| p.is_absolute() && is_executable_file(p))
        }
        None => find_program("muse", &env).ok(),
    }
}

/// The file that changes when `muse` is updated: [`VERSION_FILE`] beside the launcher (after links), since an
/// update can leave the launcher itself as it was; without one, `muse` itself.
pub fn installed(muse: &Path) -> Option<BinId> {
    let launcher = std::fs::canonicalize(muse).ok()?;
    BinId::of(&launcher.with_file_name(VERSION_FILE)).or_else(|| BinId::of(muse))
}

/// One read: find muse, check its name and version (cached per install in `cache`), then `muse usage --json`.
/// Another program named `muse` is no Muse Code: `not-installed`.
pub async fn read(
    cache: &mut VersionCache,
    tmp: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    note: &dyn Fn(Note),
) -> Read {
    let Some((bin, id)) = locate(env).and_then(|bin| installed(&bin).map(|id| (bin, id))) else {
        *cache = VersionCache::default();
        return Read::failed(ReadState::NotInstalled, None, None);
    };
    let spec = ChildSpec {
        program: &bin,
        args: &["--version"],
        env: &MUSE_ENV,
        timeout: VERSION_TIMEOUT,
    };
    let ver = match tool_version(cache, id, &spec, Some(NAME), tmp, env, note).await {
        Ok(Some(ver)) => ver,
        Ok(None) => return Read::failed(ReadState::NotInstalled, None, None),
        Err(why) => return Read::failed(ReadState::Error, Some(why), None),
    };
    if parse_version(&ver).is_none_or(|(v, _)| v < MIN_VERSION) {
        return Read::failed(ReadState::TooOld, None, Some(ver));
    }
    let spec = ChildSpec {
        args: &["usage", "--json"],
        timeout: USAGE_TIMEOUT,
        ..spec
    };
    let mut read = classify(run_sandboxed(&spec, tmp, env, note).await);
    read.ver = Some(ver);
    read
}

/// What a `usage --json` run means. The answer counts whatever the exit code; with none, Muse says "not
/// logged in" on stderr and exits 1 (measured, Muse Code 1.5.5).
pub fn classify(result: Result<Output, RunError>) -> Read {
    let out = match result {
        Ok(out) => out,
        Err(RunError::Spawn(std::io::ErrorKind::NotFound)) => {
            return Read::failed(ReadState::NotInstalled, None, None);
        }
        Err(e) => return Read::failed(ReadState::Error, Some(run_why(e)), None),
    };
    if let Some(read) = parse_usage(&out.stdout) {
        return read;
    }
    if String::from_utf8_lossy(&out.stderr)
        .to_ascii_lowercase()
        .contains("not logged in")
    {
        return Read::failed(ReadState::SignedOut, None, None);
    }
    let why = if out.code == Some(0) {
        Why::BadJson
    } else {
        Why::Exit
    };
    Read::failed(ReadState::Error, Some(why), None)
}

/// `muse usage --json`'s answer: `{schemaVersion:1, allowance:{tier, window:{usedPercent, resetsAtMs},
/// weekly:{…}, asOfMs}, reason, hint}`, or `allowance: null` and a reason. Read leniently, as agy's: a wrong
/// type is "absent". `None` when it is not that shape at all.
pub fn parse_usage(stdout: &[u8]) -> Option<Read> {
    #[derive(Deserialize)]
    struct Answer<'a> {
        #[serde(default, rename = "schemaVersion")]
        schema_version: LenientNumber,
        #[serde(borrow, default)]
        allowance: Option<&'a RawValue>,
        #[serde(borrow, default)]
        reason: LenientStr<'a>,
    }
    #[derive(Deserialize)]
    struct Allowance<'a> {
        #[serde(borrow, default)]
        tier: LenientStr<'a>,
        #[serde(borrow, default)]
        window: Option<&'a RawValue>,
        #[serde(borrow, default)]
        weekly: Option<&'a RawValue>,
        #[serde(default, rename = "asOfMs")]
        as_of_ms: LenientNumber,
    }
    let answer: Answer<'_> = serde_json::from_slice(stdout).ok()?;
    if answer.schema_version.0 != Some(SCHEMA_VERSION) {
        return None;
    }
    let allowance = answer
        .allowance
        .and_then(|raw| serde_json::from_str::<Allowance<'_>>(raw.get()).ok());
    let buckets: Vec<Bucket> = allowance
        .iter()
        .flat_map(|a| {
            [
                parse_limit(a.window, "muse-5h", "5h"),
                parse_limit(a.weekly, "muse-weekly", "weekly"),
            ]
        })
        .flatten()
        .collect();
    let Some(allowance) = allowance.filter(|_| !buckets.is_empty()) else {
        return Some(match answer.reason.get() {
            Some("not_logged_in") => Read::failed(ReadState::SignedOut, None, None),
            Some("no_allowance") => Read::failed(ReadState::Error, Some(Why::NoAllowance), None),
            _ => Read::failed(ReadState::Error, Some(Why::NoData), None),
        });
    };
    Some(Read {
        plan: allowance.tier.non_empty().map(bounded_str),
        at: allowance.as_of_ms.0.and_then(epoch_ms),
        ..Read::ok(vec![Group {
            name: "Muse Code".to_owned(),
            buckets,
        }])
    })
}

/// One limit, or `None` without a percentage. Over 100% used (Muse reports it as such) is none left.
fn parse_limit(raw: Option<&RawValue>, id: &str, window: &str) -> Option<Bucket> {
    #[derive(Deserialize)]
    struct Limit {
        #[serde(default, rename = "usedPercent")]
        used_percent: LenientNumber,
        #[serde(default, rename = "resetsAtMs")]
        resets_at_ms: LenientNumber,
    }
    let limit: Limit = serde_json::from_str(raw?.get()).ok()?;
    let used = limit.used_percent.0.filter(|p| *p >= 0.0)?;
    Some(Bucket {
        id: id.to_owned(),
        window: Some(window.to_owned()),
        left: Some(((100.0 - used) / 100.0).max(0.0)),
        resets: limit
            .resets_at_ms
            .0
            .and_then(epoch_ms)
            .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
            .map(|t| t.to_string()),
        name: None,
    })
}

/// A positive time in epoch ms, as a whole number.
fn epoch_ms(ms: f64) -> Option<i64> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "inside JavaScript's date range, far inside i64's"
    )]
    (ms > 0.0 && ms <= 8.64e15).then_some(ms as i64)
}

/// When Muse Code was last used, as epoch ms: the newest of its session index and its prompt history. Two
/// stats. `muse usage` changes neither (measured, Muse Code 1.5.5), so our own read is never use.
pub fn last_used(env: &impl EnvLookup) -> Option<i64> {
    let data = PathBuf::from(data_home(env)).join("muse");
    mtime_ms(&data.join("session-index.db")).max(mtime_ms(&data.join("tui-history.jsonl")))
}

/// When Muse Code's settings folder last changed, as epoch ms: signing in writes there, and a signed-out
/// `muse usage` does not (measured, Muse Code 1.5.5). One stat of the folder; nothing in it is opened.
pub fn cli_launched_at(env: &impl EnvLookup) -> Option<i64> {
    let config = env("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| Path::new(&home_text(env)).join(".config"), PathBuf::from);
    mtime_ms(&config.join("muse"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Muse Code 1.5.5 prints (it names no account).
    const ANSWER: &str = r#"{"schemaVersion":1,"allowance":{"tier":"Muse Code Everyday Usage","window":{"usedPercent":25,"resetsAtMs":1798859920000},"weekly":{"usedPercent":0,"resetsAtMs":1799020800000},"asOfMs":1798842007883,"source":"mint"},"reason":null,"hint":null}"#;

    fn out(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            code: Some(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    fn bucket(id: &str, window: &str, left: f64, resets: Option<&str>) -> Bucket {
        Bucket {
            id: id.to_owned(),
            window: Some(window.to_owned()),
            left: Some(left),
            resets: resets.map(str::to_owned),
            name: None,
        }
    }

    fn buckets(read: &Read) -> Vec<Bucket> {
        read.groups.iter().flat_map(|g| g.buckets.clone()).collect()
    }

    #[test]
    fn the_answer_reads_as_two_limits_a_plan_and_its_time() {
        let read = classify(Ok(out(0, ANSWER, "")));
        assert_eq!((read.state, read.why), (ReadState::Ok, None));
        assert_eq!(read.plan.as_deref(), Some("Muse Code Everyday Usage"));
        assert_eq!(read.at, Some(1_798_842_007_883));
        assert_eq!(
            buckets(&read),
            [
                bucket("muse-5h", "5h", 0.75, Some("2027-01-02T03:18:40Z")),
                bucket("muse-weekly", "weekly", 1.0, Some("2027-01-04T00:00:00Z")),
            ]
        );
    }

    #[test]
    fn over_100_percent_is_none_left_and_a_missing_percentage_is_no_limit() {
        let with = |window: &str, weekly: &str| {
            classify(Ok(out(
                0,
                &format!(
                    r#"{{"schemaVersion":1,"allowance":{{"window":{window},"weekly":{weekly}}}}}"#
                ),
                "",
            )))
        };
        let over = with(
            r#"{"usedPercent":137.5,"resetsAtMs":"soon"}"#,
            r#"{"resetsAtMs":1799020800000}"#,
        );
        assert_eq!(over.state, ReadState::Ok);
        assert_eq!((over.plan.as_deref(), over.at), (None, None));
        assert_eq!(buckets(&over), [bucket("muse-5h", "5h", 0.0, None)]);
        for (window, weekly) in [
            ("null", "null"),
            ("{}", r#"{"usedPercent":null}"#),
            (r#"{"usedPercent":"0"}"#, "7"),
            (r#"{"usedPercent":-1}"#, "[]"),
        ] {
            let none = with(window, weekly);
            assert_eq!(
                (none.state, none.why),
                (ReadState::Error, Some(Why::NoData)),
                "{window} {weekly}: never read as 0% used"
            );
        }
    }

    #[test]
    fn every_reason_and_failure_has_its_state() {
        let reason = |r: &str| {
            format!(r#"{{"schemaVersion":1,"allowance":null,"reason":{r},"hint":"Try later."}}"#)
        };
        for (r, state, why) in [
            (r#""not_logged_in""#, ReadState::SignedOut, None),
            (
                r#""no_allowance""#,
                ReadState::Error,
                Some(Why::NoAllowance),
            ),
            (r#""no_usage""#, ReadState::Error, Some(Why::NoData)),
            (
                r#""server_sent_no_usage""#,
                ReadState::Error,
                Some(Why::NoData),
            ),
            (r#""a_new_reason""#, ReadState::Error, Some(Why::NoData)),
            ("null", ReadState::Error, Some(Why::NoData)),
        ] {
            for code in [0, 1] {
                let read = classify(Ok(out(code, &reason(r), "")));
                assert_eq!((read.state, read.why), (state, why), "{r} exit {code}");
                assert_eq!(read.groups, []);
            }
        }
        // Recorded, signed out (Muse Code 1.5.5).
        let signed_out = "muse usage: not logged in: run `muse login` first\n";
        let read = classify(Ok(out(1, "", signed_out)));
        assert_eq!((read.state, read.why), (ReadState::SignedOut, None));
        let missing = classify(Err(RunError::Spawn(std::io::ErrorKind::NotFound)));
        assert_eq!(missing.state, ReadState::NotInstalled);
        for (result, why) in [
            (Err(RunError::Timeout), Why::Timeout),
            (Err(RunError::TooLarge), Why::TooLarge),
            (Ok(out(2, "", "boom")), Why::Exit),
            (Ok(out(0, "", "")), Why::BadJson),
            (Ok(out(0, "I am not sure what you mean.", "")), Why::BadJson),
            (
                Ok(out(0, ANSWER.get(..90).unwrap_or_default(), "")),
                Why::BadJson,
            ),
            (
                Ok(out(
                    0,
                    &ANSWER.replace("\"schemaVersion\":1", "\"schemaVersion\":2"),
                    "",
                )),
                Why::BadJson,
            ),
        ] {
            let read = classify(result);
            assert_eq!((read.state, read.why), (ReadState::Error, Some(why)));
        }
    }

    /// No data keeps the earlier numbers, their time and the plan; a sign-out drops them.
    #[test]
    fn no_data_keeps_the_earlier_reading_with_its_time() {
        let mut st = crate::usage::ProviderState::default();
        let read_at = 1_798_842_100_000;
        st.apply(classify(Ok(out(0, ANSWER, ""))), read_at);
        let (groups, plan) = (st.groups.clone(), st.plan.clone());
        assert_eq!(st.at, Some(1_798_842_007_883), "Muse's own time");
        let none = r#"{"schemaVersion":1,"allowance":null,"reason":"server_sent_no_usage"}"#;
        st.apply(classify(Ok(out(0, none, ""))), read_at + 900_000);
        assert_eq!(
            (st.state, st.why),
            (Some(ReadState::Error), Some(Why::NoData))
        );
        assert_eq!(
            (st.at, &st.groups, &st.plan),
            (Some(1_798_842_007_883), &groups, &plan)
        );
        st.apply(Read::failed(ReadState::SignedOut, None, None), read_at);
        assert_eq!((st.at, st.groups.len(), st.plan), (None, 0, None));
        // A time ahead of this computer's clock counts as now.
        let mut st = crate::usage::ProviderState::default();
        st.apply(classify(Ok(out(0, ANSWER, ""))), 1_798_842_000_000);
        assert_eq!(st.at, Some(1_798_842_000_000));
    }

    #[cfg(unix)]
    fn plant(path: &Path, text: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A launcher like Muse's: the version comes from [`VERSION_FILE`] beside it, and every call is logged.
    #[cfg(unix)]
    fn fake_muse(dir: &Path, version: &str, usage: &str) -> PathBuf {
        let path = dir.join("muse");
        let d = dir.display();
        plant(
            &path,
            &format!(
                "#!/bin/sh\necho \"$*\" >> {d}/calls\n\
                 [ \"$MUSE_NO_AUTO_UPDATE$MUSE_LOGIN\" = 10 ] || exit 9\n\
                 [ \"$1\" = --version ] && {{ echo \"Muse Code $(cat {d}/{VERSION_FILE})\"; exit 0; }}\n{usage}\n"
            ),
        );
        std::fs::write(dir.join(VERSION_FILE), version).unwrap();
        path
    }

    #[cfg(unix)]
    fn env_for(bin: &Path) -> impl Fn(&str) -> Option<String> + '_ {
        move |k: &str| match k {
            "NOMO_MUSE_BIN" => Some(bin.display().to_string()),
            "PATH" => Some("/usr/bin:/bin".to_owned()),
            _ => None,
        }
    }

    /// Through a fake muse: the version is asked once per install, an old one is never asked for usage, and
    /// an update that leaves the launcher as it was is noticed.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn a_read_through_a_fake_muse() {
        let dir = crate::base::fsx::testdir::TestDir::new("muse-usage-read");
        let tmp = dir.path().join("tmp");
        let bin = fake_muse(
            dir.path(),
            "1.4.12",
            &format!("cat <<'JSON'\n{ANSWER}\nJSON"),
        );
        let calls = || std::fs::read_to_string(dir.path().join("calls")).unwrap();
        let env = env_for(&bin);
        let mut cache = VersionCache::default();
        for _ in 0..2 {
            let old = read(&mut cache, &tmp, &env, &|_| {}).await;
            assert_eq!(
                (old.state, old.ver.as_deref()),
                (ReadState::TooOld, Some("1.4.12"))
            );
        }
        assert_eq!(calls(), "--version\n", "never asked for usage");

        std::fs::write(dir.path().join(VERSION_FILE), "1.4.13 (build)").unwrap();
        assert_ne!(
            installed(&bin),
            cache.bin,
            "the collector sees an update too"
        );
        for _ in 0..2 {
            let ok = read(&mut cache, &tmp, &env, &|_| {}).await;
            assert_eq!(
                (ok.state, ok.ver.as_deref()),
                (ReadState::Ok, Some("1.4.13"))
            );
        }
        assert_eq!(
            calls(),
            "--version\n--version\nusage --json\nusage --json\n"
        );

        // A version it cannot read: not asked for usage either.
        std::fs::write(dir.path().join(VERSION_FILE), "nightly").unwrap();
        let odd = read(&mut cache, &tmp, &env, &|_| {}).await;
        assert_eq!((odd.state, odd.why), (ReadState::Error, Some(Why::BadJson)));
        assert!(calls().ends_with("usage --json\n--version\n"));

        let gone = dir.path().join("gone");
        let read = read(&mut cache, &tmp, &env_for(&gone), &|_| {}).await;
        assert_eq!(read.state, ReadState::NotInstalled);
        assert_eq!(cache, VersionCache::default());
    }

    /// Another program named `muse` is asked only for its version, and no more often than a missing tool. A
    /// Muse Code that stops answering after it was known is an error instead.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn another_program_named_muse_is_not_muse_code() {
        let dir = crate::base::fsx::testdir::TestDir::new("muse-other-program");
        let tmp = dir.path().join("tmp");
        let bin = dir.path().join("muse");
        let env = env_for(&bin);
        let calls = dir.path().join("calls");
        let log = format!("#!/bin/sh\necho \"$*\" >> {}\n", calls.display());
        for answer in [
            "echo 'MusE sequencer 4.2.1'",
            "echo 'bad option' >&2; exit 2",
        ] {
            plant(&bin, &format!("{log}{answer}\n"));
            let _ = std::fs::remove_file(&calls);
            let mut cache = VersionCache::default();
            let other = read(&mut cache, &tmp, &env, &|_| {}).await;
            assert_eq!((other.state, other.ver), (ReadState::NotInstalled, None));
            assert_eq!(std::fs::read_to_string(&calls).unwrap(), "--version\n");
            assert_eq!((installed(&bin), None), (cache.bin, cache.ver), "{answer}");
        }

        let mut cache = VersionCache {
            bin: None,
            ver: Some("1.5.5".to_owned()),
        };
        let broken = read(&mut cache, &tmp, &env, &|_| {}).await;
        assert_eq!(
            (broken.state, broken.why),
            (ReadState::Error, Some(Why::Exit))
        );
    }

    /// A hung `muse usage` is killed at the timeout and reported as an error, not a hang.
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn a_hung_muse_is_an_error_after_the_timeout() {
        let dir = crate::base::fsx::testdir::TestDir::new("muse-usage-hang");
        let bin = fake_muse(dir.path(), "1.5.5", "sleep 60");
        let spec = ChildSpec {
            program: &bin,
            args: &["usage", "--json"],
            env: &MUSE_ENV,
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

    /// Found on `PATH` or where its installer puts it; a release build ignores the seam.
    #[cfg(unix)]
    #[test]
    fn locate_finds_the_installer_folder_and_a_release_ignores_the_seam() {
        let dir = crate::base::fsx::testdir::TestDir::new("muse-locate");
        let bin = dir.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        plant(&bin.join("muse"), "#!/bin/sh\n");
        let seam = dir.path().join("seam");
        plant(&seam, "#!/bin/sh\n");
        let env = |k: &str| match k {
            "HOME" => Some(dir.path().display().to_string()),
            "NOMO_MUSE_BIN" => Some(seam.display().to_string()),
            _ => None,
        };
        assert_eq!(locate_in(&env, true), Some(seam.clone()));
        assert_eq!(locate_in(&env, false), Some(bin.join("muse")));
        let relative = |k: &str| (k == "NOMO_MUSE_BIN").then(|| "bin/muse".to_owned());
        assert_eq!(locate_in(&relative, true), None);
    }

    /// Use is a session or a typed prompt, and a sign-in is the settings folder: each read of ours that
    /// rewrites the sign-in file inside it is not use.
    #[test]
    fn use_and_sign_in_are_told_apart() {
        let dir = crate::base::fsx::testdir::TestDir::new("muse-last-used");
        let home = dir.path().display().to_string();
        let only_home = |k: &str| matches!(k, "HOME" | "USERPROFILE").then(|| home.clone());
        assert_eq!(
            (last_used(&only_home), cli_launched_at(&only_home)),
            (None, None)
        );
        std::fs::create_dir_all(dir.path().join(".config/muse")).unwrap();
        assert!(cli_launched_at(&only_home).is_some());
        assert_eq!(last_used(&only_home), None);
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("muse")).unwrap();
        std::fs::write(data.join("muse/session-index.db"), "").unwrap();
        let xdg = |k: &str| (k == "XDG_DATA_HOME").then(|| data.display().to_string());
        assert!(last_used(&xdg).is_some());
        assert_eq!(last_used(&only_home), None, "XDG_DATA_HOME is respected");
    }
}
