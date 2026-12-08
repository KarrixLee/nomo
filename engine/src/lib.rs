//! The Nomo plugin engine as a library: every module of plan section 3.2. The `nomo` binary
//! (`src/main.rs`) is a thin dispatcher over [`cli::run`].
//!
//! Why a library target in the same package (still one package, no workspace): the foundation built in
//! M2 is used by later milestones' entries, so its public items are API, not dead code; and integration
//! tests (`tests/`) can drive the real modules, which the cross-engine and process-table checks need.
//! LTO makes the split free at run time.

pub mod activity;
pub mod agents;
pub mod base;
pub mod cli;
pub mod codex_bridge;
pub mod commands;
pub mod crypto;
pub mod desktop;
pub mod focus;
pub mod helper;
pub mod hold;
pub mod hook;
pub mod lan;
pub mod opencode_bridge;
pub mod outbox;
pub mod presence;
pub mod session;
pub mod setup;
pub mod usage;
pub mod wire;
