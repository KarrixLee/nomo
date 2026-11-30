//! Phone commands: intake from the worker's responses and the LAN, validation, execution
//! (`cc-watchdog.ts:1175-1780`: `extractCommands`, `parseCommandPayload`, `commandIsFresh`,
//! `bufferCommands`, `drainCommands`, `interruptSession`, `releaseFocusedTuiUserInputHold`,
//! `publishReplyReceipts`, `acceptLanCommand`).
//!
//! The relay is BLIND: it carries an opaque id and a sealed blob, so the allow-list, freshness and
//! de-duplication all live here, and nothing is acted on before the blob authenticates.

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use serde::Deserialize;

use crate::base::bounded::BoundedSet;
use crate::base::json::from_object_text;

use super::run::Cycle;
use super::services::LanCommand;

/// The most commands taken from one response (`COMMANDS_PER_RESPONSE_MAX`).
pub const COMMANDS_PER_RESPONSE_MAX: usize = 8;
/// The buffer's bound (`COMMAND_BUFFER_MAX`): a command past it is dropped.
pub const COMMAND_BUFFER_MAX: usize = 32;
/// Command ids remembered against a re-delivery (`EXECUTED_COMMAND_IDS_MAX`).
pub const EXECUTED_COMMAND_IDS_MAX: usize = 64;
/// Sealed nonces remembered against replay (`SEEN_NONCES_MAX`).
pub const SEEN_NONCES_MAX: usize = 512;
/// Prefix of a LAN-delivered command's id (`LAN_COMMAND_ID_PREFIX`).
pub const LAN_COMMAND_ID_PREFIX: &str = "lan:";

/// One command as it arrives: an opaque id and the sealed payload. Nothing is trustworthy until the blob
/// decrypts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedCommand {
    pub id: String,
    pub blob: String,
}

/// The buffer and the two dedupe sets. Every collection is bounded: the buffer at
/// [`COMMAND_BUFFER_MAX`], the sets FIFO at [`EXECUTED_COMMAND_IDS_MAX`] / [`SEEN_NONCES_MAX`].
#[derive(Debug)]
pub struct CommandState {
    pub buffer: Vec<SealedCommand>,
    pub executed_ids: BoundedSet,
    pub seen_nonces: BoundedSet,
}

impl CommandState {
    pub fn new() -> Self {
        Self {
            buffer: Vec::new(),
            executed_ids: BoundedSet::new(EXECUTED_COMMAND_IDS_MAX),
            seen_nonces: BoundedSet::new(SEEN_NONCES_MAX),
        }
    }

    /// `bufferCommands`: append until the bound, drop the rest.
    pub fn buffer(&mut self, commands: Vec<SealedCommand>) {
        for command in commands {
            if self.buffer.len() >= COMMAND_BUFFER_MAX {
                break;
            }
            self.buffer.push(command);
        }
    }

    /// `acceptLanCommand`'s buffering half: `lan:<nonce>`, dropped when the buffer is full.
    pub fn accept_lan(&mut self, command: LanCommand) {
        if self.buffer.len() < COMMAND_BUFFER_MAX {
            self.buffer.push(SealedCommand {
                id: format!("{LAN_COMMAND_ID_PREFIX}{}", command.nonce),
                blob: command.blob,
            });
        }
    }
}

impl Default for CommandState {
    fn default() -> Self {
        Self::new()
    }
}

/// `extractCommands(body)`: the `commands` array of a 2xx body, at most [`COMMANDS_PER_RESPONSE_MAX`],
/// keeping only entries whose `id` and `blob` are non-empty strings. Anything else (not JSON, no array)
/// is no commands. A stranger can reach this (the relay's reply), so it is fuzzed.
pub fn extract_commands(body: &str) -> Vec<SealedCommand> {
    #[derive(Deserialize)]
    struct Body {
        #[serde(default)]
        commands: Option<serde_json::Value>,
    }
    let mut scratch = None;
    let Some(Body {
        commands: Some(serde_json::Value::Array(list)),
    }) = from_object_text::<Body>(body, &mut scratch)
    else {
        return Vec::new();
    };
    list.into_iter()
        .filter_map(|item| {
            let id = item.get("id")?.as_str().filter(|s| !s.is_empty())?;
            let blob = item.get("blob")?.as_str().filter(|s| !s.is_empty())?;
            Some(SealedCommand {
                id: id.to_owned(),
                blob: blob.to_owned(),
            })
        })
        .take(COMMANDS_PER_RESPONSE_MAX)
        .collect()
}

/// `drainCommands` (serialised with every other drain by construction: one loop owns the buffer). M6 IN
/// PROGRESS: not ported yet (drops the buffer).
pub async fn drain(cx: &mut Cycle<'_>) -> usize {
    cx.state.commands.buffer.clear();
    0
}
