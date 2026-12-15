//! Every test that starts a built binary goes through tests/support/mod.rs's `Sandbox` (a throwaway HOME and
//! state folder, an emptied environment). A test that ran `nomo cc-watchdog` with the inherited environment
//! took over a developer's live pairing (2026-12-08); this keeps that from coming back.

use std::path::{Path, PathBuf};

// Spelled in two halves so that this file does not match itself.
const BIN_PATH_MACRO: &str = concat!("CARGO_BIN_", "EXE_");
const RUN: &str = concat!("Command::", "new(");
const INSPECT_PATHS: [&str; 2] = [concat!("nomo_", "file"), concat!("nomo_desktop_", "file")];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry
            .unwrap_or_else(|e| panic!("list {}: {e}", dir.display()))
            .path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn only_the_sandbox_starts_the_built_binaries() {
    let tests = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
    let support = tests.join("support").join("mod.rs");
    let mut files = Vec::new();
    rust_files(&tests, &mut files);
    assert!(
        files.contains(&support) && files.len() > 2,
        "the walk saw {files:?}: the check would pass blind"
    );
    let mut offenders = Vec::new();
    for file in files.iter().filter(|f| **f != support) {
        let text = std::fs::read_to_string(file)
            .unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
        for (n, line) in text.lines().enumerate() {
            let raw_path = line.contains(BIN_PATH_MACRO);
            let runs_inspect_path =
                line.contains(RUN) && INSPECT_PATHS.iter().any(|p| line.contains(p));
            if raw_path || runs_inspect_path {
                offenders.push(format!("{}:{}: {}", file.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "start built binaries through tests/support/mod.rs's Sandbox (a throwaway HOME, an emptied \
         environment), never from their path with the inherited environment:\n{}",
        offenders.join("\n")
    );
}
