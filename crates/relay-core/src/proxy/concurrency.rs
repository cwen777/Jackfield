//! Per-virtual-key active concurrency tracking for in-flight chat requests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Counts in-flight chat requests per virtual key.
///
/// The tracker is runtime-only and lives outside the hot config snapshot, so
/// config reloads never reset live counts. Entries are removed when their
/// count returns to zero.
#[derive(Debug, Default)]
pub struct VKeyConcurrencyTracker {
    counts: Mutex<HashMap<String, usize>>,
}

impl VKeyConcurrencyTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Increment the active request count for `vkey_id` and return a guard
    /// that decrements it on drop.
    pub fn begin(self: &Arc<Self>, vkey_id: &str) -> VKeyConcurrencyGuard {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *counts.entry(vkey_id.to_string()).or_insert(0) += 1;
        VKeyConcurrencyGuard {
            tracker: Arc::clone(self),
            vkey_id: vkey_id.to_string(),
        }
    }

    pub fn active(&self, vkey_id: &str) -> u64 {
        let counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counts.get(vkey_id).copied().unwrap_or(0) as u64
    }

    pub fn snapshot(&self) -> HashMap<String, u64> {
        let counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counts
            .iter()
            .map(|(vkey_id, count)| (vkey_id.clone(), *count as u64))
            .collect()
    }

    fn end(&self, vkey_id: &str) {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let remove = match counts.get_mut(vkey_id) {
            Some(count) if *count > 1 => {
                *count -= 1;
                false
            }
            Some(_) => true,
            None => false,
        };
        if remove {
            counts.remove(vkey_id);
        }
    }
}

/// Releases one active concurrency slot for a virtual key when dropped.
#[must_use = "dropping the guard releases the concurrency slot immediately"]
pub struct VKeyConcurrencyGuard {
    tracker: Arc<VKeyConcurrencyTracker>,
    vkey_id: String,
}

impl Drop for VKeyConcurrencyGuard {
    fn drop(&mut self) {
        self.tracker.end(&self.vkey_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_tracks_nested_counts_and_removes_entry_at_zero() {
        let tracker = Arc::new(VKeyConcurrencyTracker::new());
        assert_eq!(tracker.active("vk-a"), 0);
        assert!(tracker.snapshot().is_empty());

        let first = tracker.begin("vk-a");
        assert_eq!(tracker.active("vk-a"), 1);
        let second = tracker.begin("vk-a");
        assert_eq!(tracker.active("vk-a"), 2);
        assert_eq!(tracker.snapshot().get("vk-a"), Some(&2));

        let other = tracker.begin("vk-b");
        assert_eq!(tracker.active("vk-b"), 1);
        let snapshot = tracker.snapshot();
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot.get("vk-a"), Some(&2));
        assert_eq!(snapshot.get("vk-b"), Some(&1));

        drop(second);
        assert_eq!(tracker.active("vk-a"), 1);
        drop(first);
        assert_eq!(tracker.active("vk-a"), 0);
        assert!(!tracker.snapshot().contains_key("vk-a"));
        assert_eq!(tracker.active("vk-b"), 1);

        drop(other);
        assert_eq!(tracker.active("vk-b"), 0);
        assert!(tracker.snapshot().is_empty());
    }
}
