//! The server's side of remote runs (mac remote runner design 2026-11-20): which run went to which
//! runner, what each runner still has to fetch, and the pipes of every live remote run.

use std::collections::HashMap;

use super::runners::{Runner, usable};

#[derive(Default)]
struct Inner {
    /// run id → the runner it went to.
    picks: HashMap<String, String>,
}

/// Shared by the scheduler, the runner routes and the API.
#[derive(Default)]
pub struct Board {
    inner: std::sync::Mutex<Inner>,
}

impl Board {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Picks a usable runner with room for `run_id` and records it. A task bound to a runner
    /// (`bound`) takes only that one, whatever the label; otherwise one carrying `label`, least
    /// busy first, then by name.
    pub fn claim(
        &self,
        run_id: &str,
        runners: &[Runner],
        label: Option<&str>,
        bound: Option<&str>,
        now: i64,
        allow_unsandboxed: bool,
    ) -> Option<String> {
        let mut g = self.lock();
        let busy = |g: &Inner, name: &str| g.picks.values().filter(|r| *r == name).count() as u32;
        let best = runners
            .iter()
            .filter(|r| match bound {
                Some(b) => r.name == b,
                None => label.is_some_and(|l| r.has_label(l)),
            })
            .filter(|r| usable(r, now, allow_unsandboxed).is_ok())
            .map(|r| (busy(&g, &r.name), r))
            .filter(|(n, r)| *n < r.max_runs)
            .min_by(|(a, x), (b, y)| a.cmp(b).then(x.name.cmp(&y.name)))
            .map(|(_, r)| r.name.clone())?;
        g.picks.insert(run_id.to_owned(), best.clone());
        Some(best)
    }

    pub fn release(&self, run_id: &str) {
        self.lock().picks.remove(run_id);
    }

    pub fn runner_of(&self, run_id: &str) -> Option<String> {
        self.lock().picks.get(run_id).cloned()
    }

    /// How many runs use the runner now.
    pub fn in_use(&self, runner: &str) -> u32 {
        self.lock().picks.values().filter(|r| *r == runner).count() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::runners::tests::ready;

    #[test]
    fn claim_respects_label_bound_max_runs_and_usable() {
        let now = crate::db::now_ms();
        let b = Board::default();
        let mut a = ready("a", &["xcode"], now);
        a.max_runs = 2;
        let rs = vec![a, ready("b", &["xcode"], now), ready("c", &[], now)];
        assert_eq!(
            b.claim("r1", &rs, Some("xcode"), None, now, false).as_deref(),
            Some("a")
        );
        assert_eq!(
            b.claim("r2", &rs, Some("xcode"), None, now, false).as_deref(),
            Some("b"),
            "least busy"
        );
        assert_eq!(
            b.claim("r3", &rs, Some("xcode"), None, now, false).as_deref(),
            Some("a")
        );
        assert_eq!(b.claim("r4", &rs, Some("xcode"), None, now, false), None, "all full");
        assert_eq!(
            b.claim("r5", &rs, Some("c"), None, now, false).as_deref(),
            Some("c"),
            "a name is a label"
        );
        b.release("r2");
        assert_eq!(b.in_use("b"), 0);
        assert_eq!(
            b.claim("r6", &rs, None, Some("b"), now, false).as_deref(),
            Some("b"),
            "bound, no label"
        );
        b.release("r6");
        assert_eq!(
            b.claim("r7", &rs, Some("xcode"), Some("c"), now, false),
            None,
            "bound wins over the label"
        );
        assert_eq!(b.claim("r8", &rs, None, None, now, false), None);
        let mut off = rs.clone();
        off[1].paused = true;
        assert_eq!(
            b.claim("r9", &off, Some("xcode"), None, now, false),
            None,
            "a is full, b paused"
        );
        assert_eq!(b.runner_of("r1").as_deref(), Some("a"));
    }
}
