//! The helper's half: a phone message or Interrupt for a Muse Code session, over one short connection. Blocking
//! (the helper runs it on its blocking pool); every step has its own limit, so the whole of it has one too.

use super::msp::{self, Connection, MspError, Muse};
use crate::session::SessionId;

/// What the phone asked for.
#[derive(Clone)]
pub enum Act {
    /// Stop this turn.
    Interrupt {
        turn: Option<String>,
    },
    Say(String),
}

/// A message is the user's own words: `Debug` says only that there is one.
impl std::fmt::Debug for Act {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Act::Interrupt { .. } => "Interrupt",
            Act::Say(_) => "Say",
        })
    }
}

/// Why nothing was done, or why nobody knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotDone {
    /// The session is not running, or this Muse does not offer a connection to it.
    NotAttachable,
    /// Too many at once (`helper/muse_work.rs`).
    Busy,
    /// Its turn came too late: the phone asked more than two minutes ago.
    TooOld,
    /// This computer is not paired with the phone that asked any more.
    OtherPairing,
    /// The phone sent an Interrupt after it, before its turn came.
    Interrupted,
    /// The message's receipt could not be written, so nobody could tell later whether it was said.
    Unsaved,
    /// Muse was never asked, or said no.
    Msp(MspError),
    /// Muse was asked, and then there was no answer, or none this build can read: it may have been done.
    Unknown(MspError),
}

impl NotDone {
    pub const fn as_str(self) -> &'static str {
        match self {
            NotDone::NotAttachable => "not-attachable",
            NotDone::Busy => "busy",
            NotDone::TooOld => "too-old",
            NotDone::OtherPairing => "other-pairing",
            NotDone::Interrupted => "interrupted",
            NotDone::Unsaved => "unsaved",
            NotDone::Msp(e) | NotDone::Unknown(e) => e.as_str(),
        }
    }
}

/// Do it. Never tried twice: after a timeout the first try may still have landed.
///
/// # Errors
///
/// See [`NotDone`].
pub fn perform(muse: Muse<'_>, session: &SessionId, act: &Act, now_ms: i64) -> Result<(), NotDone> {
    if !msp::attachable(muse, session) {
        return Err(NotDone::NotAttachable);
    }
    let mut connection = Connection::open(muse, session, now_ms).map_err(NotDone::Msp)?;
    match act {
        Act::Interrupt { turn } => connection.interrupt(turn.as_deref(), now_ms),
        Act::Say(text) => connection.say(text, now_ms),
    }
    .map_err(|e| match e {
        MspError::Spawn | MspError::Refused(_) => NotDone::Msp(e),
        MspError::Timeout | MspError::Closed | MspError::Shape => NotDone::Unknown(e),
    })
}
