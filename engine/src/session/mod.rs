//! Session records and the marker files beside them, and the ids that name them.

pub mod folder;
pub mod marker;
pub mod record;
pub mod state;

use std::fmt;

/// The relay's cap on a session id (`server/src/cc.ts`), in bytes.
pub const ID_MAX_BYTES: usize = 128;

/// Is `id` safe to splice into a file name in the state directory? Non-empty, at most 128 bytes, no `/`
/// and no NUL, and not `.` or `..`. Anything else could name a path outside `sessions/` (`Path::join` with
/// an absolute id REPLACES the directory), so it is refused at the boundary, once.
fn is_file_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= ID_MAX_BYTES
        && !id.contains(['/', '\0'])
        && id != "."
        && id != ".."
}

/// A session id, parsed once where it enters the engine (hook stdin, a record's file name, a phone
/// command). Every file-name builder takes `&SessionId`, never a bare string.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SessionId(String);

impl SessionId {
    pub fn parse(id: &str) -> Option<Self> {
        is_file_safe_id(id).then(|| Self(id.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SessionId({:?})", self.0)
    }
}

/// An Antigravity conversation id: the prefix of its reply files (`<conv>.<mid>.agy-inbox`), same rules.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ConversationId(String);

impl ConversationId {
    pub fn parse(id: &str) -> Option<Self> {
        is_file_safe_id(id).then(|| Self(id.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ConversationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ConversationId({:?})", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_that_could_leave_the_state_dir_are_refused() {
        for bad in [
            "",
            "/etc/passwd",
            "..",
            ".",
            "a/b",
            "../x",
            "a\0b",
            &"x".repeat(129),
        ] {
            assert!(SessionId::parse(bad).is_none(), "{bad:?}");
            assert!(ConversationId::parse(bad).is_none(), "{bad:?}");
        }
        for good in [
            "s1",
            "0b8c-uuid",
            "codex-pid-42",
            "a.b",
            "...",
            &"x".repeat(128),
        ] {
            assert_eq!(
                SessionId::parse(good).map(|s| s.as_str().to_owned()),
                Some(good.to_owned())
            );
        }
    }
}
