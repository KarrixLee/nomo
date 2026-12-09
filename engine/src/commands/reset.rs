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
//! Exit 0: "nothing to reset" is a normal outcome. Exit 1 only when `reset.lock` stays held past its wait (a
//! stuck Nomo Desktop or another reset, NOM-345): then nothing is changed and the user is told what to quit.
//! The helper restarts on the next hook, or from Nomo Desktop; on Windows, where no hook starts it, `reset`
//! starts the installed Nomo Desktop when none runs.

use std::fs::TryLockError;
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
use crate::desktop::{Gate, LockMode};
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

/// How long `reset` waits for `reset.lock` (NOM-345): past the longest a Nomo Desktop start holds it
/// (`keeper::START_WAIT`), so only a stuck holder runs it out. Scaled by `NOMO_TIME_SCALE` in tests.
const RESET_LOCK_WAIT: Duration =
    crate::desktop::keeper::START_WAIT.saturating_add(Duration::from_secs(10));

/// Who holds `reset.lock` up (NOM-345): another `reset` holds it exclusively, a Nomo Desktop start shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    Desktop,
    Reset,
}

/// Asked with a shared try-lock on a fresh handle: refused means an exclusive holder, another reset (a
/// terminal's, or Nomo Desktop's menu running one). Granted means a shared holder, Nomo Desktop starting the
/// watchdog; the grant goes with the handle at once. Whatever cannot tell, and a lock free by now, counts as
/// Nomo Desktop only when one runs.
fn holder(paths: &StatePaths) -> Holder {
    let refused = crate::helper::ownership::open_lock_file(&paths.reset_lock(), false)
        .is_ok_and(|lock| matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock)));
    if !refused && crate::desktop::companion_alive(paths) {
        Holder::Desktop
    } else {
        Holder::Reset
    }
}

/// What `reset` says while it waits for `reset.lock`.
fn waiting_line(holder: Holder) -> String {
    let secs = RESET_LOCK_WAIT.as_secs();
    match holder {
        Holder::Desktop => {
            format!("Waiting for Nomo Desktop to finish starting the watchdog (up to {secs} s)…")
        }
        Holder::Reset => format!("Waiting for another reset to finish (up to {secs} s)…"),
    }
}

/// What `reset` says when `reset.lock` stayed held past [`RESET_LOCK_WAIT`]; it then changed nothing. Nomo
/// Desktop holds it only while it starts the watchdog, so one still holding it is stuck.
fn held_up_line(paths: &StatePaths, holder: Holder) -> String {
    let again = terminal_command(paths, "reset");
    if holder == Holder::Reset {
        return format!(
            "Nothing was reset: another reset is still running (in another window, or from Nomo Desktop's menu). Let it finish, or close the window it runs in, then run {again} again."
        );
    }
    // Only the Mac app has an icon (`src/bin/nomo-desktop`). On Windows the reset run next starts Nomo
    // Desktop again itself (`Comeback::StartDesktop`); elsewhere the user opens it again.
    let quit = if cfg!(target_os = "macos") {
        format!(
            "Quit it: click its icon in the menu bar and choose Quit Nomo Desktop (if it does not respond, force quit nomo-desktop in Activity Monitor). Then run {again} again, and open Nomo Desktop again from Applications."
        )
    } else if cfg!(windows) {
        format!(
            "Close it: open Task Manager, find nomo-desktop.exe under Details and choose End task. Then run {again} again (it starts Nomo Desktop again)."
        )
    } else {
        format!(
            "Stop it (for example `pkill -x nomo-desktop`), then run {again} again, and start Nomo Desktop again."
        )
    };
    format!("Nothing was reset: Nomo Desktop seems stuck and is holding up the reset. {quit}")
}

/// What stopping the helper found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stopped {
    Killed,
    StalePidfile,
    None,
    /// Windows: asked and then stopped hard, and it still runs as the helper: the pidfile is kept, so the
    /// next start still sees it (removing it would leave a helper nothing can find).
    #[cfg_attr(
        not(windows),
        expect(dead_code, reason = "a hard stop that fails is Windows' alone")
    )]
    StillRunning,
}

/// `pidAlive(pid)` on a JavaScript number: `process.kill(pid, 0)` succeeds or fails with EPERM. Node
/// refuses a non-int32 pid (a throw: not alive). A pid of 0 or below is NO PROCESS (plan D60): TypeScript
/// handed it to `kill`, where `kill(0, 0)` addresses our own process group, `kill(-1, 0)` every process we
/// may signal and `kill(-n, 0)` group `n`, so such a record survived every reset.
fn js_pid_alive(pid: f64) -> bool {
    if pid.fract() != 0.0 || pid <= 0.0 || pid > f64::from(i32::MAX) {
        return false;
    }
    Pid::from_f64(pid).is_some_and(procs::alive)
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

/// `stopWatchdog`: pidfile → pid → VERIFY its command line names `cc-watchdog` → SIGTERM (Windows: a stop
/// request, then a hard stop after its grace) → wait for it to exit (bounded) → remove the pidfile. A stale pidfile (dead or recycled pid) is removed, nothing killed.
pub(crate) fn stop_helper(paths: &StatePaths) -> Stopped {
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
        // Windows (NOM-328): asked to stop first, stopped hard only after the grace (Killed then, however long
        // it takes to finish exiting); the wait below then follows it as on Unix.
        #[cfg(windows)]
        {
            use crate::helper::ownership::{HelperStop, stop_helper_and_wait};
            killed = stop_helper_and_wait(&pidfile, pid) != HelperStop::NotStopped;
            // NotStopped is also a recycled pid (then gone, and the pidfile stale): only the helper still
            // running keeps it.
            if !killed && procs::command_line(pid).is_some_and(|cmd| is_helper_command(&cmd)) {
                return Stopped::StillRunning;
            }
        }
        #[cfg(unix)]
        {
            killed = procs::terminate(pid);
        }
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

/// Who starts the helper again once `reset` stopped it, so its lines say only what will happen.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Comeback {
    /// A running Nomo Desktop, as soon as `reset.lock` is let go.
    Desktop,
    /// Windows: none runs, so `reset` starts this installed Nomo Desktop (this build's, paired) at its end.
    StartDesktop(std::path::PathBuf),
    /// Windows: as `StartDesktop`, but this terminal is elevated (`install::starts_elevated`), so `reset`
    /// starts nothing that would run elevated.
    Elevated,
    /// macOS and Linux: the next hook.
    NextSession,
    /// Windows, unpaired, this build's Nomo Desktop installed: it starts the helper once paired.
    WhenPaired,
    /// Windows: no Nomo Desktop of this build is installed (or a test run, which starts none).
    NoDesktop,
}

impl Comeback {
    /// What `reset` says after it stopped a running helper.
    fn stopped_line(&self) -> &'static str {
        match self {
            Comeback::Desktop | Comeback::StartDesktop(_) => {
                "Stopped the watchdog (Nomo Desktop starts it again when this reset is done)."
            }
            // The line at the end says why nothing is started and what to do.
            Comeback::Elevated => "Stopped the watchdog.",
            Comeback::NextSession => {
                "Stopped the watchdog (it restarts automatically on your next session)."
            }
            Comeback::WhenPaired => {
                "Stopped the watchdog (Nomo Desktop starts it again once this computer is paired)."
            }
            Comeback::NoDesktop => {
                "Stopped the watchdog (on Windows only Nomo Desktop starts it, and this version's is not installed: run `npx nomo-ai`)."
            }
        }
    }
}

/// [`Comeback`] from what runs and what is installed. `desktop`: a Nomo Desktop holds its lock now; `paired`:
/// a config is there; `installed`: on Windows, this build's installed Nomo Desktop (`None` off Windows);
/// `elevated`: this terminal would start it elevated.
fn comeback(
    desktop: bool,
    paired: bool,
    installed: Option<std::path::PathBuf>,
    elevated: bool,
) -> Comeback {
    if desktop {
        return Comeback::Desktop;
    }
    if !cfg!(windows) {
        return Comeback::NextSession;
    }
    match installed {
        None => Comeback::NoDesktop,
        Some(_) if !paired => Comeback::WhenPaired,
        Some(_) if elevated => Comeback::Elevated,
        Some(companion) => Comeback::StartDesktop(companion),
    }
}

/// Windows: the installed Nomo Desktop when it is THIS build's (an older one would start an older helper, as
/// `pair` refuses too), never in a test run (`NOMO_SKIP_WATCHDOG=1` starts nothing). `None` elsewhere.
fn companion_to_start(seams: &Seams) -> Option<std::path::PathBuf> {
    if seams.skip_helper {
        return None;
    }
    #[cfg(windows)]
    if let Some(installed) = crate::desktop::install::installed(&process_env)
        && crate::desktop::install::is_this_build(&installed.dir)
    {
        return Some(installed.companion);
    }
    None
}

/// The way back's line (Windows, NOM-328): said only once a Nomo Desktop will act on it.
const STARTUP_AGAIN: &str = "Nomo Desktop adds itself to Startup apps again (it keeps the on/off switch you set in Task Manager).";

/// Windows (NOM-328): the way back to start at sign-in after it was turned off, when Task Manager lists nothing
/// (Nomo Desktop normally lists a gone item again switched off, `login_item::Action::RestoreOff`; this is for when
/// it could not). Before the helper stops, so Nomo Desktop's next sync, when it starts the
/// helper again, already sees it. True when the user's "off" was forgotten. Said now only when a Nomo Desktop
/// runs or waits for a pairing; a Nomo Desktop `reset` starts says it once it came up ([`start_desktop`]).
fn way_back(paths: &StatePaths, comeback: &Comeback) -> bool {
    // Windows' alone: on macOS the menu's "Start at login" is the way back.
    let forgot = cfg!(windows) && crate::desktop::login_item::forget_turned_off(paths);
    if forgot {
        match comeback {
            Comeback::Desktop => print(STARTUP_AGAIN),
            Comeback::WhenPaired => print(
                "Nomo Desktop adds itself to Startup apps again once this computer is paired (it keeps the on/off switch you set in Task Manager).",
            ),
            Comeback::StartDesktop(_)
            | Comeback::Elevated
            | Comeback::NextSession
            | Comeback::NoDesktop => {}
        }
    }
    forgot
}

/// Windows: start the installed Nomo Desktop at the end of `reset` (none runs, and no hook starts the helper
/// there). It waits for `reset.lock`, held until `reset` returns, before it starts the helper. True when it
/// came up.
fn start_desktop(paths: &StatePaths, companion: &std::path::Path) -> bool {
    let started = crate::desktop::install::start_companion_checked(companion, paths);
    print(&match &started {
        Ok(true) => {
            "Started Nomo Desktop: it starts the watchdog again and keeps it running.".to_owned()
        }
        Ok(false) => "Nomo Desktop was started but is not running after 5 s (an antivirus may still be checking it); status shows whether it runs now.".to_owned(),
        Err(e) => format!("Nomo Desktop could not be started ({e}): run reset again."),
    });
    matches!(started, Ok(true))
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

/// Step 0 of [`reset`]: `reset.lock`, exclusively, held while the returned gate lives (NOM-338). Nomo Desktop
/// starts the helper again as soon as it stops, so it waits for this lock first; without it a new helper's
/// courier would replay the frames being cleared and two activity scans would write the same files
/// (NOM-261). Waits while Nomo Desktop is starting a helper (`keeper::START_WAIT`) or another reset runs, at
/// most [`RESET_LOCK_WAIT`] (NOM-345). Held past that, the holder is stuck: [`Gate::StillHeld`], said here,
/// and reset stops before it changes anything, because going on would bring back the very race the lock
/// prevents, and the stuck holder is not this process's to stop. A lock that cannot be taken
/// ([`Gate::Failed`]) changes nothing but that wait: reset then runs as it did before 2.5.8 (a hook could
/// always start a helper meanwhile).
fn take_reset_lock(paths: &StatePaths, seams: &Seams) -> Gate {
    let gate = crate::desktop::lock_within(
        &paths.reset_lock(),
        LockMode::Exclusive,
        RESET_LOCK_WAIT.mul_f64(seams.time_scale),
        || print(&waiting_line(holder(paths))),
    );
    if matches!(gate, Gate::StillHeld) {
        print(&held_up_line(paths, holder(paths)));
    }
    gate
}

/// `reset()`. 0, or 1 when `reset.lock` stayed held and nothing was changed.
fn reset(paths: &StatePaths, seams: &Seams) -> i32 {
    // 0. `reset.lock`, held to the end.
    let _gate = match take_reset_lock(paths, seams) {
        Gate::StillHeld => return 1,
        gate => gate,
    };
    // The pairing is needed for the phone-side ends and the activity summary; local cleanup works unpaired.
    let config = config::load_config(paths);
    let comeback = comeback(
        crate::desktop::companion_alive(paths),
        config.is_some(),
        companion_to_start(seams),
        crate::desktop::install::starts_elevated(&process_env),
    );
    // Windows (NOM-328): the way back to start at sign-in, before the helper stops (`way_back`).
    let forgot = way_back(paths, &comeback);
    // 1. The helper.
    print(match stop_helper(paths) {
        Stopped::Killed => comeback.stopped_line(),
        Stopped::StalePidfile => "Removed a stale watchdog pidfile (no watchdog was running).",
        Stopped::None => "No watchdog running.",
        Stopped::StillRunning => {
            "The watchdog is still running: it could not be stopped (close it in Task Manager)."
        }
    });

    // 2. The session sweep.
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
    // 5. Windows: no hook starts the helper there (`start_desktop`), and none is started elevated.
    match &comeback {
        Comeback::StartDesktop(companion) => {
            if start_desktop(paths, companion) && forgot {
                print(STARTUP_AGAIN);
            }
        }
        Comeback::Elevated => print(crate::desktop::install::NOT_STARTED_ELEVATED),
        Comeback::Desktop | Comeback::NextSession | Comeback::WhenPaired | Comeback::NoDesktop => {}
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

    /// Windows' way back to start at sign-in: `reset` forgets the user's turned-off record (Nomo Desktop adds
    /// the item again at its next sync), and Nomo's own opt-out stays.
    #[cfg(windows)]
    #[test]
    fn reset_forgets_the_turned_off_record_and_keeps_the_opt_out() {
        let dir = crate::base::fsx::testdir::TestDir::new("reset-login-item");
        let paths = StatePaths::at(dir.path());
        std::fs::write(paths.login_item(), "turned-off").unwrap();
        std::fs::write(paths.no_login_item(), "").unwrap();
        assert_eq!(reset(&paths, &Seams::from_env(&|_: &str| None)), 0);
        assert!(!paths.login_item().exists(), "the turned-off record stayed");
        assert!(paths.no_login_item().exists(), "the opt-out went");
    }

    /// `reset` says who starts the helper again, and only what is true: a running Nomo Desktop; on Windows
    /// (no hook starts it there) the installed one `reset` starts itself when paired, else nobody until a
    /// pairing or an install; elsewhere the next hook.
    #[test]
    fn reset_says_who_starts_the_watchdog_again() {
        let companion = std::path::PathBuf::from("nomo-desktop.exe");
        let some = || Some(companion.clone());
        assert_eq!(comeback(true, false, some(), true), Comeback::Desktop);
        if cfg!(windows) {
            assert_eq!(
                comeback(false, true, some(), false),
                Comeback::StartDesktop(companion.clone())
            );
            assert_eq!(comeback(false, false, some(), false), Comeback::WhenPaired);
            assert_eq!(comeback(false, true, None, false), Comeback::NoDesktop);
            assert_eq!(
                comeback(false, false, None, false),
                Comeback::NoDesktop,
                "unpaired with nothing installed: no Nomo Desktop to wait for a pairing"
            );
            assert_eq!(
                comeback(false, true, some(), true),
                Comeback::Elevated,
                "an admin terminal starts nothing elevated"
            );
        } else {
            assert_eq!(comeback(false, true, None, false), Comeback::NextSession);
        }
        // Only the next hook "restarts automatically on your next session", which no Windows case says.
        for windows in [
            Comeback::StartDesktop(companion.clone()),
            Comeback::Elevated,
            Comeback::WhenPaired,
            Comeback::NoDesktop,
        ] {
            assert!(
                !windows.stopped_line().contains("next session"),
                "{windows:?}"
            );
        }
        // A test run starts no Nomo Desktop.
        let test_run =
            Seams::from_env(&|k: &str| (k == "NOMO_SKIP_WATCHDOG").then(|| "1".to_owned()));
        assert_eq!(companion_to_start(&test_run), None);
    }

    /// NOM-345: a holder of `reset.lock` that never lets go (a stuck Nomo Desktop: alive, so the OS keeps its
    /// lock) no longer hangs `reset`. It gives up within its wait, exits 1 and changes nothing. A second handle
    /// of the same file contends like another process (`flock` per open file, `LockFileEx` per handle).
    #[test]
    fn reset_stops_without_changes_when_the_reset_lock_stays_held() {
        let dir = crate::base::fsx::testdir::TestDir::new("reset-held-up");
        let paths = StatePaths::at(dir.path());
        let stuck = crate::helper::ownership::open_lock_file(&paths.reset_lock(), true).unwrap();
        stuck.lock().unwrap();
        std::fs::create_dir_all(paths.sessions_dir()).unwrap();
        let record = paths.sessions_dir().join("dead.json");
        std::fs::write(&record, r#"{"pid":-1}"#).unwrap();
        std::fs::write(paths.watchdog_pid(), "999999999").unwrap();
        // A 300 ms wait instead of 30 s, then 3 s: room for the first reset's lock thread, which takes the lock
        // and lets go of it once `stuck` goes, on a loaded runner.
        let scaled = |scale: &'static str| {
            Seams::from_env(&move |k: &str| match k {
                "NOMO_TIME_SCALE" => Some(scale.to_owned()),
                "NOMO_SKIP_WATCHDOG" => Some("1".to_owned()),
                _ => None,
            })
        };
        let seams = scaled("0.01");
        // An exclusive holder is another reset, Nomo Desktop or not.
        assert_eq!(holder(&paths), Holder::Reset);
        let started = std::time::Instant::now();
        assert_eq!(reset(&paths, &seams), 1);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(record.exists(), "a held-up reset cleared a session");
        assert!(
            paths.watchdog_pid().exists(),
            "a held-up reset removed the pidfile"
        );
        // Let go: the same reset now runs to the end.
        drop(stuck);
        assert_eq!(reset(&paths, &scaled("0.1")), 0);
        assert!(!record.exists());
        // What it says names who holds it up and what to do.
        assert!(held_up_line(&paths, Holder::Desktop).contains("Nomo Desktop seems stuck"));
        assert!(held_up_line(&paths, Holder::Reset).contains("another reset is still running"));
        // A shared holder, with a Nomo Desktop running, is that Nomo Desktop starting the watchdog.
        let open = |path: std::path::PathBuf| {
            crate::helper::ownership::open_lock_file(&path, true).unwrap()
        };
        let desktop = open(paths.companion_lock());
        desktop.lock().unwrap();
        let start = open(paths.reset_lock());
        start.lock_shared().unwrap();
        assert_eq!(holder(&paths), Holder::Desktop);
    }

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
        // D60: a pid of 0 or below is no process (TypeScript's kill(0, 0) / kill(-1, 0) kept the record).
        for pid in ["0", "-0", "-1", "-2", "-99999"] {
            assert!(should_clear(Some(&format!(r#"{{"pid":{pid}}}"#))), "{pid}");
        }
    }
}
