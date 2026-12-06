//! The LAN answer store (`lan-listener.ts` `createLanAnswerStore`, `lanAnswerStore`; TR-86).
//!
//! The phone can hand an approval answer straight to the helper over the local network. The listener
//! writes it here; the loopback `answer-poll` op serves it to a hold (a separate process), and the
//! in-process Codex relay reads it directly and uses [`AnswerStore::waiter`] to skip its 3 s poll tick.
//! One store per helper: [`AnswerStore`] is a cheap handle, and every handle sees the same entries.
//!
//! FIRST-WRITER-WINS, mirroring the worker's answer route: a second `answer` for a live requestId is
//! acknowledged (the phone must never see an error for a duplicate it deliberately raced) but does NOT
//! overwrite. Two different blobs for one requestId can only mean a retry or a racing tap, and the hold
//! has already been told about the first.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;
use tokio::sync::oneshot;

use crate::base::clock::UnixMillis;

/// How long a stored answer is served, in both directions of clock skew (`LAN_ANSWER_TTL_MS`).
pub const LAN_ANSWER_TTL_MS: i64 = 120_000;
/// `LAN_ANSWER_TTL_MS` as the helper uses it: `scaled(120_000, NOMO_TIME_SCALE)`.
pub fn scaled_ttl_ms(time_scale: f64) -> i64 {
    let ms = crate::base::seams::scaled(120_000.0, time_scale);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "scaled() of 120 000 by a factor in (0, 1] is a small positive whole number"
    )]
    let whole = ms as i64;
    whole
}

/// FIFO cap on stored answers (`LAN_ANSWER_STORE_MAX`).
pub const LAN_ANSWER_STORE_MAX: usize = 64;

/// One stored answer: the untouched e2eKey-sealed blob (the store never opens it) and when it arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanAnswer {
    pub answer_blob: String,
    pub at: UnixMillis,
}

/// What [`AnswerStore::put`] did; the listener fires the worker echo exactly once per `Stored`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    Stored,
    Duplicate,
}

#[derive(Debug)]
struct Inner {
    ttl_ms: i64,
    max: usize,
    /// Insertion-ordered, which is what makes the eviction FIFO (a JS `Map`).
    entries: IndexMap<String, LanAnswer>,
    /// Waiters per requestId. Bounded: a waiter is removed when its answer lands, and dropped (closed)
    /// senders are pruned on every registration and put, so only live awaiters are kept.
    waiters: IndexMap<String, Vec<oneshot::Sender<()>>>,
}

impl Inner {
    fn live(&self, entry: &LanAnswer, now: UnixMillis) -> bool {
        now.0 - entry.at.0 <= self.ttl_ms && entry.at.0 - now.0 <= self.ttl_ms
    }

    fn peek(&mut self, request_id: &str, now: UnixMillis) -> Option<LanAnswer> {
        let entry = self.entries.get(request_id)?;
        if self.live(entry, now) {
            return Some(entry.clone());
        }
        // Expired: dropped on read.
        self.entries.shift_remove(request_id);
        None
    }

    fn prune_closed_waiters(&mut self) {
        self.waiters.retain(|_, list| {
            list.retain(|tx| !tx.is_closed());
            !list.is_empty()
        });
    }
}

/// A handle on the helper's one answer store.
///
/// Shared ownership is real here: the listener's request tasks write it and the Codex relay task reads
/// it. The `Mutex` is the plainest correct tool for that: every critical section is a few map operations,
/// never held across an `.await`, and on the helper's single-threaded runtime it is never contended (the
/// lock only exists because the handle must be `Send` to move into a spawned task).
#[derive(Debug)]
pub struct AnswerStore {
    inner: Arc<Mutex<Inner>>,
}

impl Default for AnswerStore {
    fn default() -> Self {
        Self::new(LAN_ANSWER_TTL_MS, LAN_ANSWER_STORE_MAX)
    }
}

/// Resolves when an answer for its requestId is stored (or at once, if one already was). Dropping it is
/// the TypeScript `cancel()`: nothing stays registered.
#[derive(Debug)]
pub struct AnswerWaiter {
    rx: Option<oneshot::Receiver<()>>,
}

impl AnswerWaiter {
    /// Wait for the answer. A store that goes away (every handle dropped) also ends the wait, so a racing
    /// awaiter is never left pending, as TypeScript's `cancel()` settles the promise.
    pub async fn arrived(&mut self) {
        if let Some(rx) = self.rx.as_mut() {
            let _ = rx.await;
            self.rx = None;
        }
    }
}

impl AnswerStore {
    pub fn new(ttl_ms: i64, max: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                ttl_ms,
                max,
                entries: IndexMap::new(),
                waiters: IndexMap::new(),
            })),
        }
    }

    /// A second handle on the same store, for another task (RUST-STYLE 1: the shared ownership is visible).
    #[must_use]
    pub fn share(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding this lock aborts the process (`panic = "abort"`), so a poisoned lock can
        // only be seen in a unit test; its data is still a consistent map either way.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Store unless this requestId already holds a live answer.
    pub fn put(&self, request_id: &str, answer_blob: &str, at: UnixMillis) -> PutOutcome {
        let mut inner = self.lock();
        if let Some(existing) = inner.entries.get(request_id)
            && inner.live(existing, at)
        {
            return PutOutcome::Duplicate;
        }
        // Re-insert so an expired entry's slot moves to the END of the FIFO.
        inner.entries.shift_remove(request_id);
        inner.entries.insert(
            request_id.to_owned(),
            LanAnswer {
                answer_blob: answer_blob.to_owned(),
                at,
            },
        );
        while inner.entries.len() > inner.max {
            inner.entries.shift_remove_index(0);
        }
        if let Some(list) = inner.waiters.shift_remove(request_id) {
            for tx in list {
                // A waiter that already went away is not an error.
                let _ = tx.send(());
            }
        }
        inner.prune_closed_waiters();
        PutOutcome::Stored
    }

    /// The live answer for this requestId. Non-destructive: TTL is the only thing that removes an entry.
    pub fn peek(&self, request_id: &str, now: UnixMillis) -> Option<LanAnswer> {
        self.lock().peek(request_id, now)
    }

    /// A waiter for this requestId, already resolved when a live answer is present.
    pub fn waiter(&self, request_id: &str, now: UnixMillis) -> AnswerWaiter {
        let mut inner = self.lock();
        if inner.peek(request_id, now).is_some() {
            return AnswerWaiter { rx: None };
        }
        inner.prune_closed_waiters();
        let (tx, rx) = oneshot::channel();
        inner
            .waiters
            .entry(request_id.to_owned())
            .or_default()
            .push(tx);
        AnswerWaiter { rx: Some(rx) }
    }

    /// Stored entry count (diagnostics and tests).
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Registered waiter count (the bound test).
    pub fn waiter_count(&self) -> usize {
        self.lock().waiters.values().map(Vec::len).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: UnixMillis = UnixMillis(1_000_000);

    fn at(ms: i64) -> UnixMillis {
        UnixMillis(T0.0 + ms)
    }

    #[test]
    fn first_writer_wins_while_live_and_ttl_is_symmetric() {
        let store = AnswerStore::default();
        assert_eq!(store.put("r1", "A", T0), PutOutcome::Stored);
        assert_eq!(store.put("r1", "B", at(1)), PutOutcome::Duplicate);
        assert_eq!(
            store.peek("r1", at(120_000)).map(|a| a.answer_blob),
            Some("A".to_owned())
        );
        assert_eq!(
            store.peek("r1", at(-120_000)).map(|a| a.answer_blob),
            Some("A".to_owned())
        );
        // Expired: dropped on peek, and a new writer may store.
        assert!(store.peek("r1", at(120_001)).is_none());
        assert!(store.is_empty());
        assert_eq!(store.put("r1", "C", at(200_000)), PutOutcome::Stored);
    }

    #[test]
    fn an_expired_entry_is_overwritten_and_moves_to_the_end_of_the_fifo() {
        let store = AnswerStore::new(10, 2);
        store.put("a", "1", T0);
        store.put("b", "2", at(5));
        // `a` expired at put time: re-inserted at the end, so `b` is now the oldest.
        assert_eq!(store.put("a", "3", at(20)), PutOutcome::Stored);
        store.put("c", "4", at(21));
        assert!(store.peek("b", at(21)).is_none());
        assert_eq!(
            store.peek("a", at(21)).map(|a| a.answer_blob),
            Some("3".to_owned())
        );
    }

    #[test]
    fn fifo_cap_evicts_the_oldest() {
        let store = AnswerStore::default();
        for i in 0..70 {
            store.put(&format!("r{i}"), "x", T0);
        }
        assert_eq!(store.len(), LAN_ANSWER_STORE_MAX);
        assert!(store.peek("r5", T0).is_none());
        assert!(store.peek("r6", T0).is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn waiter_resolves_on_put_or_at_once_and_drop_unregisters() {
        let store = AnswerStore::default();
        let mut w = store.waiter("r1", T0);
        assert_eq!(store.waiter_count(), 1);
        let writer = store.share();
        writer.put("r1", "A", T0);
        w.arrived().await;
        assert_eq!(store.waiter_count(), 0);

        // Pre-resolved when present.
        let mut ready = store.waiter("r1", T0);
        ready.arrived().await;

        // Dropped waiters are pruned (the bound).
        for _ in 0..10 {
            drop(store.waiter("r2", T0));
        }
        let _live = store.waiter("r3", T0);
        assert_eq!(store.waiter_count(), 1);
    }
}
