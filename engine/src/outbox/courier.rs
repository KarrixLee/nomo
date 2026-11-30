//! The courier: the helper's sender of hook frames from `outbox/` (`core/courier.ts` `createCourier`).
//! One per machine, started only after the pidfile claim. Frames are sent with the HOOK's headers and
//! version (never `x-cc-role`), ordered per session by `body.ts`, one session lane at a time, under the
//! per-session lock (`outbox/locks.rs`); the merge plan is `outbox/planner.rs`.

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use std::cell::Cell;
use std::rc::Rc;

use crate::helper::nets::pending_update::ResendBackoff;
use crate::helper::run::HelperEnv;
use crate::session::SessionId;

/// What the courier needs from the helper at start-up.
#[derive(Debug)]
pub struct CourierEnv {
    pub paths: crate::base::paths::StatePaths,
    pub seams: crate::base::seams::Seams,
    pub relay: crate::wire::relay::RelayClient,
}

impl CourierEnv {
    pub fn new(env: &HelperEnv) -> Self {
        Self {
            paths: env.paths.clone(),
            seams: env.seams.clone(),
            relay: env.relay.clone(),
        }
    }
}

/// The running courier. M6 IN PROGRESS: the API is final, the body is not ported yet (it sends nothing).
#[derive(Debug)]
pub struct Courier {
    env: CourierEnv,
    resend: Rc<Cell<ResendBackoff>>,
}

impl Courier {
    /// `start()`: make `outbox/` (0700, only in a trusted state dir), watch it, scan once (frames a
    /// previous helper left).
    pub async fn start(env: CourierEnv, resend: Rc<Cell<ResendBackoff>>) -> Self {
        Self { env, resend }
    }

    /// `ensureWatching()`: re-create a watcher that died (the folder was re-made).
    pub fn ensure_watching(&mut self) {
        let _ = (&self.env, &self.resend);
    }

    /// `scan()`: the safety-net read the loop runs before every sweep.
    pub async fn scan(&mut self) {}

    /// `owns(sessionId)`: a frame of this session is waiting or in flight here, or another courier held its
    /// lock at the last scan. The reap and the retire wait while it is true (no resurrection).
    pub fn owns(&self, _id: &SessionId) -> bool {
        false
    }

    /// `pending()`: frames waiting, in flight or held. A non-zero count keeps the helper from its idle exit.
    pub fn pending(&self) -> usize {
        0
    }

    /// `drainForExit()`: one last scan, then wait until every send settled.
    pub async fn drain_for_exit(&mut self) {}

    /// `dropAll()`: delete every frame (the pairing is gone).
    pub async fn drop_all(&mut self) {}

    /// `shutdownCourier`: stop sending and write the last `outbox-stats` line (NOM-233), capped at 1 s.
    pub async fn stop(&mut self) {}
}
