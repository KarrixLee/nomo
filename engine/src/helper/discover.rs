//! Live-session discovery and the provisional reconcile (`cc-watchdog.ts:1824-2093`:
//! `discoverLiveSessions`, `buildProvisionalBlob/Envelope/Record`, `provisionalsCoveredByReal`,
//! `reconcileProvisionalsSweep`). Codex fires no hook at session open, so the helper surfaces live TUIs.

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use super::run::Cycle;

/// `reconcileProvisionalsSweep`. M6 IN PROGRESS: not ported yet.
pub async fn reconcile_provisionals(_cx: &mut Cycle<'_>) {}

/// `discoverLiveSessions`. M6 IN PROGRESS: not ported yet.
pub async fn discover_live_sessions(_cx: &mut Cycle<'_>) {}
