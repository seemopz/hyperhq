//! Per-agent retry policy (spec §6.3). Unlimited retries must never become a silent loop:
//! in backoff mode a human is notified every `notify_after` consecutive failures.

use serde::{Deserialize, Serialize};

pub const BACKOFF_BASE_MS: i64 = 60_000;
pub const BACKOFF_CAP_MS: i64 = 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum RetryPolicy {
    Backoff {
        #[serde(default = "default_notify_after")]
        notify_after: u32,
    },
    Fixed {
        attempts: u32,
    },
}

fn default_notify_after() -> u32 {
    3
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy::Backoff {
            notify_after: default_notify_after(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    RetryAt(i64),
    Block,
}

/// What to do after the `consecutive_failures`-th failure in a row (1-based).
pub fn next(policy: &RetryPolicy, consecutive_failures: u32, now_ms: i64) -> Next {
    match policy {
        RetryPolicy::Fixed { attempts } if consecutive_failures >= *attempts => Next::Block,
        RetryPolicy::Fixed { .. } => Next::RetryAt(now_ms + BACKOFF_BASE_MS),
        RetryPolicy::Backoff { .. } => {
            let shift = consecutive_failures.saturating_sub(1).min(16);
            Next::RetryAt(now_ms + (BACKOFF_BASE_MS << shift).min(BACKOFF_CAP_MS))
        }
    }
}

pub fn should_notify(policy: &RetryPolicy, consecutive_failures: u32) -> bool {
    match policy {
        RetryPolicy::Backoff { notify_after } => consecutive_failures.is_multiple_of((*notify_after).max(1)),
        RetryPolicy::Fixed { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b() -> RetryPolicy {
        RetryPolicy::default()
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(next(&b(), 1, 0), Next::RetryAt(60_000));
        assert_eq!(next(&b(), 2, 0), Next::RetryAt(120_000));
        assert_eq!(next(&b(), 10, 0), Next::RetryAt(3_600_000));
        assert_eq!(next(&b(), u32::MAX, 0), Next::RetryAt(3_600_000));
    }

    #[test]
    fn fixed_blocks_after_attempts() {
        assert_eq!(next(&RetryPolicy::Fixed { attempts: 2 }, 1, 0), Next::RetryAt(60_000));
        assert_eq!(next(&RetryPolicy::Fixed { attempts: 2 }, 2, 0), Next::Block);
    }

    #[test]
    fn backoff_notifies_every_n() {
        assert!(!should_notify(&b(), 2));
        assert!(should_notify(&b(), 3));
        assert!(!should_notify(&b(), 4));
        assert!(should_notify(&b(), 6));
        // 0 must not mean "never tell anyone" (spec §6.3).
        assert!(should_notify(&RetryPolicy::Backoff { notify_after: 0 }, 1));
    }

    #[test]
    fn parses_spec_agent_syntax() {
        let p: RetryPolicy = serde_json::from_str(r#"{"mode":"backoff"}"#).unwrap();
        assert_eq!(p, b());
        let p: RetryPolicy = serde_json::from_str(r#"{"mode":"fixed","attempts":2}"#).unwrap();
        assert_eq!(p, RetryPolicy::Fixed { attempts: 2 });
    }
}
