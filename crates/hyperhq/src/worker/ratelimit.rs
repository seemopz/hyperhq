//! How long a rate-limited Claude credential is skipped (spec 2026-11-12: per credential).

/// Used when the stream signals a limit without a reset time.
pub const DEFAULT_PAUSE_MS: i64 = 15 * 60_000;
/// Shortest pause, so a reset time in the past cannot cause a requeue loop.
pub const MIN_PAUSE_MS: i64 = 60_000;
/// Longest pause anyone can set (the weekly subscription window is 7 days).
pub const MAX_PAUSE_MS: i64 = 8 * 24 * 3_600_000;
