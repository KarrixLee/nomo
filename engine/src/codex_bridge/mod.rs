//! The Codex app-server bridge (plan 3.2, M7): a WebSocket over `codex app-server proxy`'s stdio
//! (`transport`), the JSON-RPC client (`client`), the question relay to the phone (`remote_input`,
//! `shape`), the per-pairing lifecycle (`bridge`) and the supervisor the helper's run loop drives
//! (`supervisor`: start, `sync` each cycle, `daemon_down`, `thread_wait_state`, `interrupt_turn`,
//! `shutdown`). Replaces `codex-proxy-transport.ts`, `codex-app-server-client.ts`,
//! `codex-user-input-shape.ts`, `codex-remote-input.ts`, `codex-remote-input-bridge.ts` and the bridge
//! supervisor in `cc-watchdog.ts`.

pub mod bridge;
pub mod client;
pub mod remote_input;
pub mod shape;
pub mod supervisor;
pub mod transport;
