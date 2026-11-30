//! `reset`: the user's panic button for stuck or phantom session state, WITHOUT unpairing (`entries/reset.ts`).
//!
//! 1. Stops the helper, verifying the pidfile's pid really is a `cc-watchdog` before signalling it (a
//!    recycled pid must never take out an innocent process), and removes the pidfile.
//! 2. Sweeps `sessions/*.json`: every record whose pid is dead, that is PROVISIONAL (a discovery sentinel)
//!    or corrupt gets its queued outbox frames deleted, a blob-less `op:end` under the CURRENT pairing (it
//!    clears the phone row whichever key sealed the stale blob) and its file deleted. Live ones stay.
//! 3. Forgets every Devin session's "Always allow" grants.
//! 4. When paired, scans the agents' history and sends the activity summary NOW, past the helper's 6 h
//!    gate. A hook CAN start a new helper meanwhile, so two scans may overlap; no lock: every event is
//!    deduped by id and files are written atomically, so the worst case is one extra upload.
//! 5. Pairing, keys and `config.json` are NOT touched (that is `unpair`).
//!
//! Always exit 0: "nothing to reset" is a normal outcome. The helper restarts on the next hook.

use std::time::Duration;

use super::{print, terminal_command};
use crate::activity::upload::{reset_line, run_reset_cycle};
use crate::base::config::{self, Config};
use crate::base::fsx;
use crate::base::json::{parse_object, to_js_json};
use crate::base::jsstr::{js_parse_int, js_trim};
use crate::base::paths::{StatePaths, process_env};
use crate::base::procs::{self, Pid};
use crate::base::seams::Seams;
use crate::base::tier;
use crate::base::version::PluginVersion;
use crate::helper::ownership::is_helper_command;
use crate::outbox::route::session_frame_files;
use crate::session::marker::forget_all_devin_grants;
use crate::wire::relay::{self, Auth, Role};

const USAGE: &str = "usage: reset  — stop the watchdog, clear dead/phantom session rows and send the activity summary now (keeps the pairing; watchdog restarts on the next session)";

/// A pidfile is a few bytes; a session record a few KB (a planted giant reads as corrupt: cleared). Both
/// are state files: a link in their place reads as absent (D16).
const PIDFILE_READ_LIMIT: usize = 4096;
const RECORD_READ_LIMIT: usize = 4 * 1024 * 1024;

/// The entry.
pub fn main(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--check") {
        print(USAGE);
        return 0;
    }
    reset(
        &StatePaths::from_env(&process_env),
        &Seams::from_env(&process_env),
    )
}

/// What stopping the helper found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stopped {
    Killed,
    StalePidfile,
    None,
}

/// `pidAlive(pid)` on a JavaScript number, exactly: `process.kill(pid, 0)` succeeds or fails with EPERM.
/// Node refuses a non-int32 pid (a throw: not alive). `kill(0, 0)` addresses our own process group and
/// `kill(-1, 0)` every process we may signal, so both always succeed; `kill(-n, 0)` tests group `n`.
/// (Copied as is; a record with a non-positive pid therefore survives every reset: see D60.)
fn js_pid_alive(pid: f64) -> bool {
    if pid.fract() != 0.0 || pid < f64::from(i32::MIN) || pid > f64::from(i32::MAX) {
        return false;
    }
    if pid > 0.0 {
        return Pid::from_f64(pid).is_some_and(procs::alive);
    }
    if pid >= -1.0 {
        return true;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "checked above: a whole number in i32's range"
    )]
    let group = -(pid as i32);
    rustix::process::Pid::from_raw(group).is_some_and(|g| {
        match rustix::process::test_kill_process_group(g) {
            Ok(()) => true,
            Err(e) => e == rustix::io::Errno::PERM,
        }
    })
}

/// `classifyResetSession`: clear a corrupt or pid-less record (nothing could ever reap it), a PROVISIONAL
/// one (a discovery sentinel: the very ghost this button exists for) or a dead pid; keep a live one.
fn should_clear(record_text: Option<&str>) -> bool {
    let Some(record) = record_text.and_then(parse_object) else {
        return true;
    };
    let Some(pid) = record
        .get("pid")
        .and_then(serde_json::Value::as_f64)
        .filter(|p| p.is_finite())
    else {
        return true;
    };
    if record.get("provisional") == Some(&serde_json::Value::Bool(true)) {
        return true;
    }
    !js_pid_alive(pid)
}

/// `stopWatchdog`: pidfile → pid → VERIFY its command line names `cc-watchdog` → SIGTERM → wait for it to
/// exit (bounded) → remove the pidfile. A stale pidfile (dead or recycled pid) is removed, nothing killed.
fn stop_helper(paths: &StatePaths) -> Stopped {
    let pidfile = paths.watchdog_pid();
    let Ok(raw) = fsx::read_limited(&pidfile, PIDFILE_READ_LIMIT) else {
        return Stopped::None; // no pidfile: no helper to stop
    };
    let mut killed = false;
    if let Some(pid) = js_parse_int(js_trim(&raw))
        .filter(|p| *p > 1.0)
        .and_then(Pid::from_f64)
        && procs::command_line(pid).is_some_and(|cmd| is_helper_command(&cmd))
    {
        killed = procs::terminate(pid);
        // Let it finish exiting (its SIGTERM path takes ~250 ms) so a scan it had in flight cannot write
        // activity-days.json under the activity step below. Bounded at ~1 s.
        for _ in 0..20 {
            if !killed || !procs::alive(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fsx::remove_if_present(&pidfile);
    if killed {
        Stopped::Killed
    } else {
        Stopped::StalePidfile
    }
}

/// A blob-less end envelope, in TypeScript's key order.
#[derive(serde::Serialize)]
struct End<'a> {
    v: u8,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    op: &'a str,
    prio: u8,
    ts: i64,
}

/// `postEnd`: a blob-less `op:end` for a cleared session under the current pairing, 2 s, best-effort. True
/// when the worker 2xx'd (the phone row clears). A free pairing's relay holds no rows: counts as delivered.
fn post_end(paths: &StatePaths, seams: &Seams, config: &Config, session_id: &str) -> bool {
    let now = seams.clock.now();
    if tier::is_free_mode(paths, now) {
        return true;
    }
    let Ok(body) = to_js_json(&End {
        v: 2,
        session_id,
        op: "end",
        prio: 0,
        ts: now.0,
    }) else {
        return false;
    };
    let auth = Auth {
        pairing_id: &config.pairing_id,
        pc_secret: &config.pc_secret,
    };
    let request = relay::event_request(
        &config.url,
        auth,
        &PluginVersion::current(),
        tier::local_approvals(paths),
        Role::Hook,
        body,
    );
    relay::send_blocking(&request).is_ok_and(|r| (200..300).contains(&r.status))
}

/// `s` for a count other than one.
fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// `reset()`. Always 0.
fn reset(paths: &StatePaths, seams: &Seams) -> i32 {
    // 1. The helper.
    print(match stop_helper(paths) {
        Stopped::Killed => "Stopped the watchdog (it restarts automatically on your next session).",
        Stopped::StalePidfile => "Removed a stale watchdog pidfile (no watchdog was running).",
        Stopped::None => "No watchdog running.",
    });

    // 2. The session sweep: the pairing is needed only for the phone-side end; local cleanup works unpaired.
    let config = config::load_config(paths);
    let sessions = paths.sessions_dir();
    // `readdir` → names ending `.json` (case-sensitive, as `endsWith`), sorted for a stable POST order.
    let mut ids: Vec<String> = std::fs::read_dir(&sessions)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.strip_suffix(".json").map(str::to_owned)
        })
        .collect();
    ids.sort();
    let (mut cleared, mut ended, mut kept) = (0usize, 0usize, 0usize);
    for id in &ids {
        let path = sessions.join(format!("{id}.json"));
        let text = fsx::read_limited(&path, RECORD_READ_LIMIT).ok();
        if !should_clear(text.as_deref()) {
            kept += 1;
            continue;
        }
        // Its queued hook frames (and a held end) go FIRST: reset's end is the relay's hard delete, and a
        // courier replaying an older frame after it would recreate the very row being cleared.
        let outbox = paths.outbox_dir();
        for frame in session_frame_files(paths, id) {
            fsx::remove_if_present(&outbox.join(frame));
        }
        if let Some(c) = &config
            && post_end(paths, seams, c, id)
        {
            ended += 1;
        }
        fsx::remove_if_present(&path);
        cleared += 1;
    }

    if cleared > 0 {
        let detail = if config.is_some() {
            format!(
                " ({ended} end signal{} delivered to your phone)",
                plural(ended)
            )
        } else {
            " (not paired — cleared locally only)".to_owned()
        };
        print(&format!(
            "Cleared {cleared} stale session record{}{detail}.",
            plural(cleared)
        ));
    } else {
        print("No stale sessions to clear.");
    }
    if kept > 0 {
        print(&format!(
            "Left {kept} live session{} untouched.",
            plural(kept)
        ));
    }
    // 3. Devin "Always allow" grants are forgotten too, live session or not (the next prompt just asks).
    forget_all_devin_grants(&sessions);

    // 4. The activity summary, sent now (the helper was stopped in step 1).
    if let Some(c) = &config {
        #[expect(
            clippy::cast_precision_loss,
            reason = "epoch milliseconds are far inside f64's exact integer range"
        )]
        let now = || seams.clock.now().0 as f64;
        if let Some(line) = reset_line(run_reset_cycle(paths, c, &now)) {
            print(line);
        }
    }
    print(&format!(
        "Pairing and keys were not touched — to disconnect this computer, run {}, or your agent's unpair command.",
        terminal_command(paths, "unpair")
    ));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sweep_clears_corrupt_pidless_provisional_and_dead() {
        let me = std::process::id();
        assert!(should_clear(None));
        assert!(should_clear(Some("not json")));
        assert!(should_clear(Some("[1]")));
        assert!(should_clear(Some(r#"{"pid":"123"}"#)));
        assert!(should_clear(Some(&format!(
            r#"{{"pid":{me},"provisional":true}}"#
        ))));
        assert!(!should_clear(Some(&format!(
            r#"{{"pid":{me},"provisional":"yes"}}"#
        ))));
        assert!(!should_clear(Some(&format!(r#"{{"pid":{me}}}"#))));
        assert!(should_clear(Some(r#"{"pid":1.5}"#)));
        assert!(should_clear(Some(r#"{"pid":99999999999}"#)));
        // kill(0, 0) / kill(-1, 0) succeed: TypeScript keeps such a record (D60).
        assert!(!should_clear(Some(r#"{"pid":0}"#)));
        assert!(!should_clear(Some(r#"{"pid":-1}"#)));
    }
}
