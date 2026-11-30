//! `session-trace.log` and `permission-trace.log`: one JSON object per line, `{"ts","pid",…event}`,
//! appended 0600, truncated once per process when above 256 KiB (`shared.ts` `traceSession`,
//! `permission.ts` `appendTrace`/`rotateTraceOnce`).
//!
//! Local only and best-effort: a trace write never fails the caller and never reaches stdout. Nothing
//! secret goes in: callers pass typed events, and the panic hook writes a location, never a message.

use std::cell::Cell;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use serde::Serialize;

use super::clock::UnixMillis;
use super::fsx::MODE_OWNER_ONLY;
use super::json::{JsonObject, set_key, to_js_json};

/// The size above which a trace file is emptied, once per process (`SESSION_TRACE_MAX_BYTES`, and the
/// permission trace's `TRACE_MAX_BYTES`).
pub const TRACE_MAX_BYTES: u64 = 256 * 1024;

/// One trace file, owned by the entry that writes it. The rotate-once latch is per process and per file,
/// as in TypeScript; holding it here (not in a static) keeps "once" scoped to the owner.
#[derive(Debug)]
pub struct TraceFile {
    path: PathBuf,
    rotated: Cell<bool>,
}

impl TraceFile {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            rotated: Cell::new(false),
        }
    }

    /// A second writer to a file this process already rotated (a task of the same process, e.g. the
    /// approval hold's LAN poller): it only appends. TypeScript's rotate latch is process-wide, so a second
    /// writer never rotates again.
    pub fn appender(path: PathBuf) -> Self {
        Self {
            path,
            rotated: Cell::new(true),
        }
    }

    /// Append `{ts, pid, ...event}` as one line. `event` must serialise to a JSON object; its keys follow
    /// `ts` and `pid`, and an event key named `ts` or `pid` replaces that value in place, exactly like the
    /// object spread does.
    pub fn write<E: Serialize + ?Sized>(&self, now: UnixMillis, event: &E) {
        let _ = self.try_write(now, event, None);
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
        // Neither the size check, the truncate nor the append follows a link planted at the log's path
        // (NOM-235): the engine must never empty or write into a file somewhere else. `O_NONBLOCK` keeps a
        // planted FIFO from hanging the append; it is refused as not a regular file.
        if !self.rotated.replace(true)
            && let Ok(meta) = std::fs::symlink_metadata(&self.path)
            && meta.is_file()
            && meta.len() > TRACE_MAX_BYTES
        {
            let _ = OpenOptions::new()
                .write(true)
                .truncate(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&self.path);
        }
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
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(MODE_OWNER_ONLY)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
            .ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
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

#[cfg(test)]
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
