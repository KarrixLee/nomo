//! `session-trace.log` and `permission-trace.log`: one JSON object per line, `{"ts","pid",…event}`,
//! appended 0600, emptied before a write that finds it above 256 KiB (`shared.ts` `traceSession`,
//! `permission.ts` `appendTrace`/`rotateTraceOnce`, which empty it once per process; plan D83).
//!
//! Local only and best-effort: a trace write never fails the caller and never reaches stdout. Nothing
//! secret goes in: callers pass typed events, and the panic hook writes a location, never a message.

use std::io::Write;
use std::path::PathBuf;

use serde::Serialize;

use super::clock::UnixMillis;
use super::fsx::MODE_OWNER_ONLY;
use super::json::{JsonObject, set_key, to_js_json};

/// The size above which a trace file is emptied (`SESSION_TRACE_MAX_BYTES`, and the permission trace's
/// `TRACE_MAX_BYTES`).
pub const TRACE_MAX_BYTES: u64 = 256 * 1024;

/// One trace file.
///
/// THE SIZE IS CHECKED ON EVERY WRITE (plan D83, review F1). TypeScript empties a file above 256 KiB once
/// per process, which bounds it only because hooks are short-lived: the helper runs for days, so its
/// writers (the sweep, the courier, the LAN listener, the Codex supervisor) could grow the file without
/// end. The check costs nothing: the append already `fstat`s the open file.
#[derive(Debug, Clone)]
pub struct TraceFile {
    path: PathBuf,
}

impl TraceFile {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Append `{ts, pid, ...event}` as one line. `event` must serialise to a JSON object; its keys follow
    /// `ts` and `pid`, and an event key named `ts` or `pid` replaces that value in place, exactly like the
    /// object spread does.
    pub fn write<E: Serialize + ?Sized>(&self, now: UnixMillis, event: &E) {
        let _ = self.try_write(now, event, None);
    }

    /// [`Self::write`], saying whether the line was written (a once-only note marks itself done only then).
    #[must_use]
    pub fn wrote<E: Serialize + ?Sized>(&self, now: UnixMillis, event: &E) -> bool {
        self.try_write(now, event, None).is_some()
    }

    /// [`Self::write`], then `agent` set LAST (`{ts, pid, ...event, agent}`): the OpenCode hold's sink tags
    /// every line it writes, and its tag is authoritative (an event's own `agent` keeps its slot, not its
    /// value), exactly like `ocTrace`.
    pub fn write_tagged<E: Serialize + ?Sized>(
        &self,
        now: UnixMillis,
        event: &E,
        agent: Option<&str>,
    ) {
        let _ = self.try_write(now, event, agent);
    }

    fn try_write<E: Serialize + ?Sized>(
        &self,
        now: UnixMillis,
        event: &E,
        agent: Option<&str>,
    ) -> Option<()> {
        let mut line = JsonObject::new();
        line.insert("ts".to_owned(), now.0.into());
        line.insert("pid".to_owned(), std::process::id().into());
        if let serde_json::Value::Object(fields) = serde_json::to_value(event).ok()? {
            for (key, value) in fields {
                set_key(&mut line, &key, value);
            }
        }
        if let Some(agent) = agent {
            set_key(&mut line, "agent", agent.into());
        }
        let mut text = to_js_json(&line).ok()?;
        text.push('\n');
        // Neither the size check, the truncate nor the append follows a link planted at the log's path
        // (NOM-235): the engine must never empty or write into a file somewhere else. A planted FIFO never
        // hangs it. Only a regular file of ours is appended to (D98); another user's is replaced by a fresh
        // one (NOM-266, `fsx::open_own_append`). The size is the OPEN file's, so the truncate empties exactly
        // the file this line is appended to.
        let mut file = super::fsx::open_own_append(&self.path)?;
        let meta = file.metadata().ok()?;
        if meta.len() > TRACE_MAX_BYTES {
            super::fsx::empty_appended(&file, &self.path).ok()?;
        }
        file.write_all(text.as_bytes()).ok()
    }
}

/// The most of a trace file [`scrub_command_lines`] reads: the file is truncated above 256 KiB, so a
/// bigger one is not ours to rewrite.
const SCRUB_READ_LIMIT: usize = 4 * 1024 * 1024;

/// `scrubTraceCommandLines` (NOM-242): rewrite the trace once at helper start-up so no line keeps a raw
/// `origin.ppid_command` a pre-2.5.4 plugin wrote. A line naming `"ppid_command"` is re-serialised with its
/// origin's command redacted; one that does not parse is dropped (except a last, partial line). No
/// change, no write. Absent or unreadable: nothing to scrub.
pub fn scrub_command_lines(path: &std::path::Path) {
    const KEY: &str = "\"ppid_command\"";
    let Ok(text) = super::fsx::read_limited(path, SCRUB_READ_LIMIT) else {
        return;
    };
    if !text.contains(KEY) {
        return;
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let last = lines.len().saturating_sub(1);
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let next = if line.contains(KEY) {
            super::json::parse_object(line).map_or_else(String::new, |mut event| {
                if let Some(serde_json::Value::Object(origin)) = event.get_mut("origin")
                    && let Some(serde_json::Value::String(cmd)) = origin.get_mut("ppid_command")
                {
                    *cmd = super::procs::redact_command_line(cmd);
                }
                to_js_json(&event).unwrap_or_default()
            })
        } else {
            (*line).to_owned()
        };
        if !next.is_empty() || i == last {
            out.push(next);
        }
    }
    let next = out.join("\n");
    if next != text {
        let _ = super::fsx::atomic_write(path, next.as_bytes(), Some(MODE_OWNER_ONLY));
    }
}

/// Every platform: Windows empties through a second handle (`fsx::empty_appended`, NOM-320).
#[cfg(test)]
mod emptying_tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    #[test]
    fn an_oversized_trace_is_emptied_then_holds_only_the_new_line() {
        let dir = TestDir::new("trace-empty");
        let path = dir.path().join("session-trace.log");
        let old = vec![b'x'; usize::try_from(TRACE_MAX_BYTES).unwrap() + 10];
        std::fs::write(&path, old).unwrap();
        TraceFile::new(path.clone()).write(UnixMillis(1), &serde_json::json!({ "event": "new" }));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("{\"ts\":1,"), "{text}");
        assert_eq!(text.lines().count(), 1, "{text}");
    }
}

#[cfg(test)]
// Unix only for now: these tests assert Unix file modes and owners.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::os::unix::fs::PermissionsExt;

    #[derive(Serialize)]
    struct CreateTrace<'a> {
        event: &'a str,
        #[serde(rename = "sessionId")]
        session_id: &'a str,
        pid: u32,
    }

    #[test]
    fn a_planted_link_or_fifo_is_never_written_or_emptied() {
        let dir = TestDir::new("trace-link");
        let victim = dir.path().join("victim");
        std::fs::write(
            &victim,
            vec![b'v'; usize::try_from(TRACE_MAX_BYTES).unwrap() + 10],
        )
        .unwrap();
        let path = dir.path().join("session-trace.log");
        std::os::unix::fs::symlink(&victim, &path).unwrap();
        TraceFile::new(path).write(UnixMillis(1), &serde_json::json!({ "event": "x" }));
        let after = std::fs::read(&victim).unwrap();
        assert_eq!(
            after.len(),
            usize::try_from(TRACE_MAX_BYTES).unwrap() + 10,
            "not truncated, not appended"
        );
        let fifo = dir.path().join("permission-trace.log");
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let started = std::time::Instant::now();
        TraceFile::new(fifo).write(UnixMillis(1), &serde_json::json!({ "event": "x" }));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "a FIFO never blocks the trace"
        );
    }

    #[test]
    fn scrub_redacts_raw_command_lines_once() {
        let dir = TestDir::new("trace-scrub");
        let path = dir.path().join("session-trace.log");
        let raw = "{\"ts\":1,\"origin\":{\"cwd\":\"/p\",\"ppid_command\":\"claude --secret hunter2\"}}\nnot json \"ppid_command\"\n{\"ts\":2}\n";
        std::fs::write(&path, raw).unwrap();
        scrub_command_lines(&path);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("hunter2"), "{text}");
        assert!(
            !text.contains("not json"),
            "an unparseable naming line is dropped"
        );
        assert!(text.ends_with("{\"ts\":2}\n"), "{text}");
        let clean = std::fs::read_to_string(&path).unwrap();
        scrub_command_lines(&path);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), clean, "idempotent");
    }

    #[test]
    fn a_long_lived_writer_never_grows_the_file_past_the_cap() {
        let dir = TestDir::new("trace-bound");
        let path = dir.path().join("session-trace.log");
        let trace = TraceFile::new(path.clone());
        let pad = "x".repeat(500);
        let mut peak = 0;
        for i in 0..2_000 {
            trace.write(
                UnixMillis(i),
                &serde_json::json!({ "event": "lan", "pad": pad }),
            );
            peak = peak.max(std::fs::metadata(&path).unwrap().len());
        }
        // Over 1 MB was written through one writer; the file never held more than the cap plus one line.
        assert!(peak <= TRACE_MAX_BYTES + 600, "{peak}");
    }

    #[test]
    fn lines_spread_rotation_and_mode() {
        let dir = TestDir::new("trace");
        let path = dir.path().join("session-trace.log");
        std::fs::write(
            &path,
            vec![b'x'; usize::try_from(TRACE_MAX_BYTES).unwrap() + 1],
        )
        .unwrap();
        let trace = TraceFile::new(path.clone());
        trace.write(
            UnixMillis(5),
            &CreateTrace {
                event: "create",
                session_id: "s1",
                pid: 77,
            },
        );
        trace.write(UnixMillis(6), &serde_json::json!({ "event": "retire" }));
        let text = std::fs::read_to_string(&path).unwrap();
        let me = std::process::id();
        assert_eq!(
            text,
            format!(
                "{{\"ts\":5,\"pid\":77,\"event\":\"create\",\"sessionId\":\"s1\"}}\n{{\"ts\":6,\"pid\":{me},\"event\":\"retire\"}}\n"
            )
        );
        // A fresh file is created owner-only; the oversized one was emptied exactly once.
        let fresh = dir.path().join("permission-trace.log");
        TraceFile::new(fresh.clone()).write(UnixMillis(1), &serde_json::json!({}));
        assert_eq!(
            std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
