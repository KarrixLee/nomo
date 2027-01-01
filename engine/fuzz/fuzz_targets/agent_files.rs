//! Files and rows the agents own, read by the Cursor/Devin/Antigravity hooks and `status`: Devin's
//! config.json text (stand-down scan, duplicate count), Cursor's hooks.json, Devin's lock.json, the Devin
//! session-meta cell and the Antigravity run-state rows from their SQLite databases, command lines for the
//! matchers and the rule gate. Must never panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::activity::sqlite::{devin_meta_from_cell, run_state_rows};
use nomo::agents::antigravity::approval::command_words;
use nomo::agents::devin::approval::{is_nomo_lifecycle_command, is_skill_command};
use nomo::agents::devin::hook::{installer_active, plugin_installed};
use nomo::agents::installer_lines::{Installer, command_root, duplicated};
use nomo::agents::owner::{argv0, is_app_main_binary};
use nomo::agents::title::{TITLE_MAX, display_title_from_user_text, truncate_on_word};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = installer_active(&text, &|_| true);
    for installer in [Installer::Cursor, Installer::Devin, Installer::Muse] {
        let _ = command_root(installer, &text);
        let _ = duplicated(installer, &text);
    }
    let _ = plugin_installed(&text);
    let _ = devin_meta_from_cell(&text);
    let _ = run_state_rows(&text);
    let _ = command_words(&text);
    let _ = is_nomo_lifecycle_command(&text);
    let _ = is_skill_command(&text, "/r/plugin");
    let _ = argv0(&text);
    let _ = is_app_main_binary(&text, "/Cursor.app/Contents/MacOS/Cursor");
    let _ = truncate_on_word(&text, TITLE_MAX);
    let _ = display_title_from_user_text(&text);
});
