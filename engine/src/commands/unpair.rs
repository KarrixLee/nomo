//! `unpair`: tear the pairing down (`entries/unpair.ts`): a best-effort server revoke, then the local config,
//! the hook outbox, `last-send`, `free-mode` and the pairing page. Works on BOTH config states: a completed
//! pairing and an abandoned pending one each own a server record worth revoking. "Not paired" is a clean
//! exit 0; every path exits 0.

use std::path::Path;
use std::time::Duration;

use super::pair::{read_config_text, revoke_creds, revoke_request};
use super::print;
use crate::base::fsx;
use crate::base::paths::{StatePaths, process_env};
use crate::base::tier;
use crate::session::marker::forget_all_devin_grants;
use crate::wire::relay;

/// The revoke's own ceiling, so a hung socket cannot stall the command.
const REVOKE_TIMEOUT: Duration = Duration::from_millis(5000);

const USAGE: &str = "usage: unpair [--check]  — revoke and remove this machine's Nomo pairing";

/// The entry.
pub fn main(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--check") {
        print(USAGE);
        return 0;
    }
    unpair(&StatePaths::from_env(&process_env))
}

/// `rm(path, { recursive: true, force: true })`: a folder goes with everything in it, anything else (a
/// file, a link) is unlinked. Never follows a link: a linked folder loses the link, its target survives.
/// On Windows a link to a folder (a directory symlink or a junction) is a folder entry that `remove_file`
/// refuses; `remove_dir` takes the link itself, never what it points at (as `outbox::locks` does).
fn remove_tree(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            if std::fs::remove_file(path).is_err() {
                let _ = std::fs::remove_dir(path);
            }
        }
        Err(_) => {}
    }
}

/// `unpair()`.
fn unpair(paths: &StatePaths) -> i32 {
    // Devin's Always-allow grants go first and always: one left behind (a crashed session, an earlier
    // unpair) must never grant anything again, paired or not.
    forget_all_devin_grants(&paths.sessions_dir());
    // What the phone said about its app belongs to the pairing too (`agents/app_gate.rs`).
    fsx::remove_if_present(&paths.app_agents());
    remove_tree(&paths.sessions_waiting_dir());
    // The hook outbox goes with the pairing (NOM-235): its frames are sealed for it and must not wait for
    // the next helper to delete them. After the config is gone (a hook still mid-send cannot queue for this
    // pairing again), and on the not-paired path too (frames an earlier teardown left).
    let drop_outbox = || {
        remove_tree(&paths.outbox_dir());
        remove_tree(&paths.outbox_locks_dir());
    };

    let config_path = paths.config();
    let Some(raw) = read_config_text(&config_path) else {
        drop_outbox();
        print("Not paired.");
        return 0;
    };
    if let Some(creds) = revoke_creds(&raw) {
        match relay::send_blocking(&revoke_request(&creds, REVOKE_TIMEOUT)) {
            Ok(r) if (200..300).contains(&r.status) => print("Revoked the pairing on the server."),
            // Already gone server-side (the phone forgot it, or a pending id expired): requirePCAuth 404s
            // an unknown pairing. Exactly the outcome we want, so not an error.
            Ok(r) if r.status == 404 => print("Pairing was already revoked on the server."),
            Ok(r) => print(&format!(
                "Server revoke returned HTTP {} — removing the local pairing anyway.",
                r.status
            )),
            // Network error / timeout: the local teardown still runs, so the machine ends up unpaired.
            Err(_) => {
                print("Could not reach the worker to revoke — removing the local pairing anyway.");
            }
        }
    } else {
        // A corrupt / pre-v2 config cannot be revoked (no id or secret) but is still cleaned up.
        print("Local config is not a valid pairing — removing it.");
    }
    drop(raw);

    fsx::remove_if_present(&config_path);
    drop_outbox();
    fsx::remove_if_present(&paths.last_send());
    // The tier belonged to this pairing, not the next.
    tier::clear_free_mode(paths);
    // The transient pairing page embeds the QR secret and the code.
    fsx::remove_if_present(&paths.pair_html());
    print("Unpaired ✓");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    #[test]
    fn remove_tree_never_follows_a_link() {
        let dir = TestDir::new("unpair-tree");
        let target = dir.path().join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep.json"), "{}").unwrap();
        let link = dir.path().join("outbox");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // Windows: a junction, the folder link any user can make (NOM-320).
        #[cfg(windows)]
        crate::base::fsx::testdir::junction(&link, &target);
        remove_tree(&link);
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(target.join("keep.json").exists());

        let real = dir.path().join("locks");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        std::fs::write(real.join("sub").join("a.lock"), "1").unwrap();
        remove_tree(&real);
        assert!(!real.exists());

        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        remove_tree(&file);
        assert!(!file.exists());
        remove_tree(&file); // absent: nothing to do
    }
}
