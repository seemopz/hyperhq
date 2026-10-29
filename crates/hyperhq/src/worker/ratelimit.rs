//! Subscription limits apply per billing account, across companies (spec §6.3, §13).

use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

/// Used when the stream signals a limit without a reset time.
pub const DEFAULT_PAUSE_MS: i64 = 15 * 60_000;
/// Shortest pause, so a reset time in the past cannot cause a requeue loop.
pub const MIN_PAUSE_MS: i64 = 60_000;
/// Longest pause anyone can set (the weekly subscription window is 7 days).
pub const MAX_PAUSE_MS: i64 = 8 * 24 * 3_600_000;

#[derive(Default)]
pub struct AccountState {
    account_id: Mutex<Option<String>>,
    paused_until_ms: AtomicI64,
}

impl AccountState {
    pub fn set_account(&self, id: Option<String>) {
        *self.account_id.lock().unwrap() = id;
    }

    pub fn account_id(&self) -> Option<String> {
        self.account_id.lock().unwrap().clone()
    }

    /// Extends the pause; never shortens it. Returns true if the deadline moved.
    pub fn pause_until(&self, until_ms: i64) -> bool {
        self.paused_until_ms.fetch_max(until_ms, Ordering::SeqCst) < until_ms
    }

    /// Ends the pause now (admin unpause).
    pub fn clear(&self) {
        self.paused_until_ms.store(0, Ordering::SeqCst);
    }

    pub fn paused_until(&self) -> i64 {
        self.paused_until_ms.load(Ordering::SeqCst)
    }

    pub fn is_paused(&self, now_ms: i64) -> bool {
        self.paused_until() > now_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_only_extends() {
        let a = AccountState::default();
        assert!(!a.is_paused(0));
        assert!(a.pause_until(100));
        assert!(!a.pause_until(50));
        assert!(!a.pause_until(100));
        assert_eq!(a.paused_until(), 100);
        assert!(a.is_paused(99));
        assert!(!a.is_paused(100));
    }
}
