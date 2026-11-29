//! A bounded, insertion-ordered set: FIFO eviction of the oldest entry once full (`bounded-set.ts`
//! `rememberBounded`). The replay/dedupe primitive the phone-command path is built on.
//!
//! Sharing the TYPE is not sharing the SETS: the LAN listener's outer-envelope nonces and the inner,
//! e2eKey-sealed command ids must stay in separate instances, so a flood of junk LAN envelopes can never
//! evict a real command's inner nonce and reopen the cross-channel replay window.

use indexmap::IndexSet;

/// At most `max` strings, oldest evicted first. Re-adding a present value keeps its original position,
/// exactly like a JavaScript `Set`.
#[derive(Debug, Clone)]
pub struct BoundedSet {
    items: IndexSet<String>,
    max: usize,
}

impl BoundedSet {
    pub fn new(max: usize) -> Self {
        Self {
            items: IndexSet::with_capacity(max.min(1024)),
            max,
        }
    }

    /// Remember `value`, then evict oldest-first until the set is within its bound. Returns whether the
    /// value was new (the dedupe answer callers act on).
    pub fn remember(&mut self, value: &str) -> bool {
        let inserted = !self.items.contains(value) && self.items.insert(value.to_owned());
        while self.items.len() > self.max {
            self.items.shift_remove_index(0);
        }
        inserted
    }

    pub fn contains(&self, value: &str) -> bool {
        self.items.contains(value)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::BoundedSet;

    #[test]
    fn fifo_eviction_keeps_the_bound() {
        let mut set = BoundedSet::new(3);
        for v in ["a", "b", "c"] {
            assert!(set.remember(v));
        }
        assert!(
            !set.remember("a"),
            "a duplicate is not new and does not move"
        );
        assert!(set.remember("d"));
        assert_eq!(set.len(), 3);
        assert!(
            !set.contains("a"),
            "the oldest went first, even though it was re-added"
        );
        assert!(set.contains("b") && set.contains("c") && set.contains("d"));
        for i in 0..10_000 {
            set.remember(&i.to_string());
        }
        assert_eq!(set.len(), 3);
        let mut zero = BoundedSet::new(0);
        assert!(zero.remember("x"));
        assert!(zero.is_empty());
    }
}
