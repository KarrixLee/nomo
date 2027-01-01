//! The helper's half: a phone message or Interrupt for a Muse Code session, over one short connection. Blocking
//! (the helper runs it on its blocking pool); every step has its own limit, so the whole of it has one too.

use std::path::Path;

use super::msp::{self, Connection, MspError};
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

/// Why nothing was done (or, after [`MspError::Timeout`], why nobody knows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotDone {
    /// The session is not running, or this Muse does not offer a connection to it.
    NotAttachable,
    Msp(MspError),
}

impl NotDone {
    pub const fn as_str(self) -> &'static str {
        match self {
            NotDone::NotAttachable => "not-attachable",
            NotDone::Msp(e) => e.as_str(),
        }
    }
}

/// Do it. Never tried twice: after a timeout the first try may still have landed.
///
/// # Errors
///
/// See [`NotDone`].
pub fn perform(program: &Path, session: &SessionId, act: &Act, now_ms: i64) -> Result<(), NotDone> {
    if !msp::attachable(program, session) {
        return Err(NotDone::NotAttachable);
    }
    let mut connection = Connection::open(program, session, now_ms).map_err(NotDone::Msp)?;
    match act {
        Act::Interrupt { turn } => connection.interrupt(turn.as_deref(), now_ms),
        Act::Say(text) => connection.say(text, now_ms),
    }
    .map_err(NotDone::Msp)
}
