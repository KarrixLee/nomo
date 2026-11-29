//! The Claude/Codex status pipeline (`core/hook.ts`). Synchronous: no async runtime on the normal path.

pub mod guards;
pub mod interrupt;
pub mod notify;
pub mod notify_wire;
pub mod plan;
pub mod run;
pub mod stash;
