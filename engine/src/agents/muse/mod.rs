//! Muse Code (Meta's `muse`): live session state from its hooks, and answering it from the phone.
//!
//! ```text
//!   hook.rs      the status hook: prompt → working, stop / interrupt → done, end → row retired
//!   ask.rs       Muse needs a person (its Notification hook): attach to the live session, put the pending
//!                approval or question on the phone, send the answer back, leave
//!   approval.rs  the fallback where a session cannot be attached to (Windows, and Muse builds or accounts
//!                without that feature): the PermissionRequest hook is held for the phone
//!   control.rs   the helper's side: a phone message or Interrupt, over one short connection
//!   msp.rs       the connection itself: `muse attach --stdio <session>`, one JSON-RPC message per line
//! ```
//!
//! WHY `Notification` AND NOT `PermissionRequest`: Muse fires the second BEFORE its own Auto-review, which
//! may then approve without anybody, and holding that hook hides the dialog in the terminal. Notification fires
//! only once a person is really being waited for, with the dialog already on screen; the first answer wins.
//!
//! NO PERMANENT CONNECTION: a session is attached to only while it waits for an answer, or for the seconds a
//! message or an Interrupt takes.

pub mod approval;
pub mod ask;
pub mod control;
pub mod hook;
pub mod msp;

/// The record key that says this session's Muse can be attached to (found out at each prompt, cleared when an
/// attach failed). It decides who answers the next request ([`ask`] or [`approval`]) and which buttons the
/// phone shows.
pub const ATTACH_KEY: &str = "museAttach";

/// The tag in every command and window that Nomo asks Muse's own protocol for.
pub const CLIENT_NAME: &str = "nomo";

#[cfg(test)]
mod tests;
