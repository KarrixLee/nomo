//! Muse Code (Meta's `muse`): live session state from its hooks, and answering it from the phone.
//!
//! ```text
//!   hook.rs      the status hook: prompt → working, stop / interrupt → done, end → row retired
//!   ask.rs       Muse needs a person (its Notification hook): attach to the live session, put the pending
//!                approval or question on the phone, send the answer back, leave
//!   approval.rs  the fallback on Windows, where no session can be attached to: the PermissionRequest hook is
//!                held for the phone, five minutes at most
//!   card.rs      what a card shows of an approval or a tool call; question.rs: of a question, and its answer
//!   shown.rs     hidden characters written out
//!   waiting_plan.rs  is a turn's last message a plan that waits for a go-ahead?
//!   control.rs   the helper's side: a phone message or Interrupt, over one short connection
//!   msp.rs       the connection itself: `muse attach --stdio <session>`, one JSON-RPC message per line
//! ```
//!
//! WHY `Notification` AND NOT `PermissionRequest`: Muse fires the second BEFORE its own Auto-review, which
//! may then approve without anybody, and holding that hook hides the dialog in the terminal. Notification fires
//! only once a person is really being waited for, with the dialog already on screen; the first answer wins.
//!
//! NO PERMANENT CONNECTION: a session is attached to only while it waits for an answer, or for the seconds a
//! message or an Interrupt takes. On macOS and Linux a Muse that offers no connection (an older one, or an
//! account without the feature) is not held up instead: its row only says "needs you".

pub mod approval;
pub mod ask;
pub mod card;
pub mod control;
pub mod hook;
pub mod msp;
pub mod question;
pub mod shown;
pub mod waiting_plan;

/// The record key that says this session's Muse can be attached to (found out at each prompt and at each
/// request). It decides which buttons the phone shows, never whether the next request tries again.
pub const ATTACH_KEY: &str = "museAttach";

/// The record key of a request that came after its row had finished (`hook.rs`).
pub const AFTER_DONE_KEY: &str = "museAfterDone";

/// The record key of a turn that ended with a plan waiting for a go-ahead (`waiting_plan.rs`).
pub const PLAN_WAITS_KEY: &str = "musePlanWaits";

/// The record key that says the row's last frame was that plan, and not "needs you" about a request.
pub const PLAN_SHOWN_KEY: &str = "musePlanShown";

/// The tag in every command and window that Nomo asks Muse's own protocol for.
pub const CLIENT_NAME: &str = "nomo";

#[cfg(test)]
mod tests;
