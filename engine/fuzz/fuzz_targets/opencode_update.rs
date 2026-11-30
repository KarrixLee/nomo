//! `/nomo-update`'s stranger-reachable inputs: an OpenCode stub file anyone with write access to the config
//! folder (or a project's `.opencode/`) may have written, and a plugin manifest from the working tree or a
//! remote's `git show`. Any bytes parse without panicking.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::commands::opencode_update::{accepted_target, manifest_version};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = accepted_target(&text);
    let _ = manifest_version(&text);
});
