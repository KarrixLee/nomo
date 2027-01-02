//! The background helper, `nomo cc-watchdog` (`entries/cc-watchdog.ts`). The entry name is frozen:
//! released hooks recognise the helper by `cc-watchdog` in its command line.

pub mod cmd_socket;
pub mod codex_tui;
pub mod command_nonces;
pub mod commands;
pub mod discover;
pub mod envelope;
pub mod muse_work;
pub mod nets;
pub mod ownership;
pub mod pairing_heal;
pub mod post;
pub mod record_cache;
pub mod replies;
pub mod run;
pub mod services;
pub mod sweep;
pub mod waiting;
