//! The blocking approval hold (`core/permission.ts`, `core/decision-poll.ts`). Fail-open is absolute.

pub mod approvals;
pub mod card;
pub mod codex_policy;
pub mod diff;
pub mod emit;
pub mod grant;
pub mod local_answer;
pub mod loopback;
pub mod poll;
pub mod questions;
pub mod run;
