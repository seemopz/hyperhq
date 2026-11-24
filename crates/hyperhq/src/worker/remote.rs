//! The server's side of remote runs (mac remote runner design 2026-11-20): which run went to which
//! runner, what each runner still has to fetch, and the pipes of every live remote run.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64ct::{Base64, Encoding};
use nix::sys::signal::Signal;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::{Notify, oneshot};

use super::runners::{Runner, usable};
use crate::run::supervisor::{Exit, Process};

/// What a runner has not fetched yet.
#[derive(Default)]
struct Outbox {
    jobs: Vec<String>,
    control: Vec<Value>,
}

/// A run handed to a runner, from its start until `forget`.
struct Live {
    runner: String,
    job: Value,
    /// The runner fetched the job (it started the CLI, or tried to).
    fetched: bool,
    /// The run's stdout; the events route writes into it. `None` once the exit arrived.
    stdout: Option<Arc<tokio::sync::Mutex<DuplexStream>>>,
    stderr: Option<DuplexStream>,
    exit: Option<oneshot::Sender<Exit>>,
    /// The runner stopped polling: signals cannot reach it, so the first one ends the run here.
    lost: bool,
}

#[derive(Default)]
struct Inner {
    /// run id → the runner it went to.
    picks: HashMap<String, String>,
    outbox: HashMap<String, Outbox>,
    live: HashMap<String, Live>,
}

impl Inner {
    fn push(&mut self, runner: &str, msg: Value) {
        self.outbox.entry(runner.to_owned()).or_default().control.push(msg);
    }

    /// Ends a live run on this side: closes its stream and hands `exit` to its supervisor.
    fn end(&mut self, run: &str, exit: Exit) -> Option<DuplexStream> {
        let l = self.live.get_mut(run)?;
        l.stdout = None;
        if let Some(tx) = l.exit.take() {
            let _ = tx.send(exit);
        }
        l.stderr.take()
    }
}

/// Shared by the scheduler, the runner routes and the API.
#[derive(Default, Clone)]
pub struct Board {
    inner: Arc<std::sync::Mutex<Inner>>,
    /// Wakes long-polling runners when something was queued for them.
    notify: Arc<Notify>,
}

fn signal_name(s: Signal) -> &'static str {
    match s {
        Signal::SIGINT => "INT",
        Signal::SIGTERM => "TERM",
        _ => "KILL",
    }
}

impl Board {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // shortcut: one lock for all runners; split per runner if many runners poll at once.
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

    /// Hands `run_id` to `runner`: the job waits in its outbox, and the returned `Process` is what
    /// the supervisor watches. Everything the supervisor writes to stdin (the briefing, chat
    /// input) and every signal becomes a control message for the runner.
    pub fn start_remote(&self, run_id: &str, runner: &str, job: Value) -> Process {
        let (stdin_w, mut stdin_r) = tokio::io::duplex(1 << 16);
        let (stdout_w, stdout_r) = tokio::io::duplex(1 << 20);
        let (stderr_w, stderr_r) = tokio::io::duplex(1 << 16);
        let (exit_tx, exit_rx) = oneshot::channel();
        {
            let mut g = self.lock();
            g.live.insert(
                run_id.to_owned(),
                Live {
                    runner: runner.to_owned(),
                    job,
                    fetched: false,
                    stdout: Some(Arc::new(tokio::sync::Mutex::new(stdout_w))),
                    stderr: Some(stderr_w),
                    exit: Some(exit_tx),
                    lost: false,
                },
            );
            g.outbox
                .entry(runner.to_owned())
                .or_default()
                .jobs
                .push(run_id.to_owned());
        }
        self.notify.notify_waiters();
        let (me, run, to) = (self.clone(), run_id.to_owned(), runner.to_owned());
        tokio::spawn(async move {
            let mut buf = vec![0u8; 1 << 16];
            while let Ok(n) = stdin_r.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let input = Base64::encode_string(&buf[..n]);
                me.lock().push(&to, json!({"run": run, "input": input}));
                me.notify.notify_waiters();
            }
        });
        let (me, run, to) = (self.clone(), run_id.to_owned(), runner.to_owned());
        Process {
            pid: None,
            stdin: Box::new(stdin_w),
            stdout: Box::new(stdout_r),
            stderr: Box::new(stderr_r),
            signal: Box::new(move |sig| {
                let mut g = me.lock();
                if g.live.get(&run).is_some_and(|l| l.lost) {
                    g.end(
                        &run,
                        Exit {
                            code: None,
                            signal: Some(sig as i32),
                        },
                    );
                    return;
                }
                g.push(&to, json!({"run": run, "signal": signal_name(sig)}));
                drop(g);
                me.notify.notify_waiters();
            }),
            // A dropped sender (the run was forgotten) ends it like a crash.
            exit: Box::pin(async move { Ok(exit_rx.await.unwrap_or_default()) }),
        }
    }

    /// Takes what waits for `runner`, waiting up to `wait` for something to arrive.
    pub async fn take(&self, runner: &str, wait: Duration) -> (Vec<String>, Vec<Value>) {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut g = self.lock();
                if let Some(o) = g.outbox.get_mut(runner)
                    && (!o.jobs.is_empty() || !o.control.is_empty())
                {
                    return (std::mem::take(&mut o.jobs), std::mem::take(&mut o.control));
                }
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return (Vec::new(), Vec::new());
            }
        }
    }

    /// The job of a live run of `runner`; fetching it means the runner starts it.
    pub fn bundle(&self, runner: &str, run: &str) -> Option<Value> {
        let mut g = self.lock();
        let l = g.live.get_mut(run).filter(|l| l.runner == runner)?;
        l.fetched = true;
        Some(l.job.clone())
    }

    /// Stream lines from the runner into the run's stdout. False: not this runner's live run.
    pub async fn events(&self, runner: &str, run: &str, body: &[u8]) -> bool {
        let out = {
            let g = self.lock();
            match g.live.get(run).filter(|l| l.runner == runner) {
                Some(l) => l.stdout.clone(),
                None => None,
            }
        };
        let Some(out) = out else { return false };
        let mut w = out.lock().await;
        let ok = w.write_all(body).await.is_ok();
        if ok && !body.ends_with(b"\n") && !body.is_empty() {
            let _ = w.write_all(b"\n").await;
        }
        ok
    }

    /// The runner reports the run's end. False: not this runner's run, or it already ended.
    pub async fn exit(&self, runner: &str, run: &str, exit: Exit, stderr: &str) -> bool {
        let err = {
            let mut g = self.lock();
            if !g.live.get(run).is_some_and(|l| l.runner == runner && l.exit.is_some()) {
                return false;
            }
            g.end(run, exit)
        };
        if let Some(mut e) = err {
            let _ = e.write_all(stderr.as_bytes()).await;
        }
        true
    }

    /// What a poll says the runner is running. A fetched run it no longer lists ended without
    /// an exit report: it ends here as a crash. A run it lists that is not live here (the worker
    /// restarted, or the run was given up) is killed there.
    pub fn reported(&self, runner: &str, runs: &[String]) {
        let mut g = self.lock();
        let gone: Vec<String> = g
            .live
            .iter()
            .filter(|(id, l)| l.runner == runner && l.fetched && l.exit.is_some() && !runs.contains(id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            if let Some(mut e) = g.end(&id, Exit::default()) {
                tokio::spawn(async move {
                    let _ = e
                        .write_all(b"the runner no longer runs it and sent no exit report")
                        .await;
                });
            }
        }
        let unknown: Vec<&String> = runs
            .iter()
            .filter(|r| !g.live.get(*r).is_some_and(|l| l.runner == runner))
            .collect();
        let kills: Vec<Value> = unknown.iter().map(|r| json!({"run": r, "signal": "KILL"})).collect();
        let woke = !kills.is_empty();
        for k in kills {
            g.push(runner, k);
        }
        drop(g);
        if woke {
            self.notify.notify_waiters();
        }
    }

    /// Runners that have live runs now.
    pub fn busy_runners(&self) -> Vec<String> {
        let mut v: Vec<String> = self.lock().live.values().map(|l| l.runner.clone()).collect();
        v.sort();
        v.dedup();
        v
    }

    /// The runner went quiet: its live runs can no longer be signalled, so the first signal of
    /// each ends it here. Returns them, for the scheduler to stop as `HostLost`.
    pub fn lose(&self, runner: &str) -> Vec<String> {
        let mut g = self.lock();
        g.live
            .iter_mut()
            .filter(|(_, l)| l.runner == runner && l.exit.is_some())
            .map(|(id, l)| {
                l.lost = true;
                id.clone()
            })
            .collect()
    }

    /// Drops a finished run: its pick, its pipes and anything still queued for it.
    pub fn forget(&self, run_id: &str) {
        let mut g = self.lock();
        g.picks.remove(run_id);
        if let Some(l) = g.live.remove(run_id)
            && let Some(o) = g.outbox.get_mut(&l.runner)
        {
            o.jobs.retain(|j| j != run_id);
            o.control.retain(|c| c["run"] != run_id);
        }
    }

    /// How many runs use the runner now.
    pub fn in_use(&self, runner: &str) -> u32 {
        self.lock().picks.values().filter(|r| *r == runner).count() as u32
    }
}

/// An uploaded file's path below `results/` or the memory folder: plain names only, nothing
/// hidden as `.claude` (settings planted there would load in later runs).
pub fn safe_rel(path: &str) -> Option<std::path::PathBuf> {
    let parts: Vec<&str> = path.split('/').collect();
    let ok = !parts.is_empty()
        && parts
            .iter()
            .all(|p| !p.is_empty() && *p != "." && *p != ".." && *p != ".claude" && !p.contains('\0'));
    ok.then(|| parts.iter().collect())
}

#[derive(Debug, PartialEq)]
pub enum PartError {
    /// A link (or something not a folder) on the way: refused.
    NotPlain,
    /// The part does not start at the file's current end.
    Gap,
}

/// Writes one part of an upload: `offset` 0 starts the file anew, any other must be its length.
/// Folders on the way are created; an existing link anywhere below `base` is refused.
pub fn write_part(
    base: &std::path::Path,
    rel: &std::path::Path,
    offset: u64,
    body: &[u8],
) -> anyhow::Result<Result<(), PartError>> {
    use std::io::Write;
    let mut at = base.to_owned();
    std::fs::create_dir_all(&at)?;
    let comps: Vec<_> = rel.components().collect();
    for (i, c) in comps.iter().enumerate() {
        at.push(c);
        let last = i + 1 == comps.len();
        match std::fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => return Ok(Err(PartError::NotPlain)),
            Ok(m) if !last && !m.is_dir() => return Ok(Err(PartError::NotPlain)),
            Ok(m) if last && !m.is_file() => return Ok(Err(PartError::NotPlain)),
            Ok(_) => {}
            Err(_) if !last => std::fs::create_dir(&at)?,
            Err(_) => {}
        }
    }
    let mut f = if offset == 0 {
        std::fs::File::create(&at)?
    } else {
        let f = std::fs::OpenOptions::new().append(true).open(&at)?;
        if f.metadata()?.len() != offset {
            return Ok(Err(PartError::Gap));
        }
        f
    };
    f.write_all(body)?;
    Ok(Ok(()))
}

/// Every regular file below `root` as `relative path → base64`, and every directory (relative)
/// so empty ones exist on the runner too. Links are skipped: an agent may plant them.
pub fn pack(root: &std::path::Path) -> anyhow::Result<(std::collections::BTreeMap<String, String>, Vec<String>)> {
    let mut files = std::collections::BTreeMap::new();
    let mut dirs = Vec::new();
    let mut todo = vec![root.to_owned()];
    while let Some(dir) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd {
            let e = e?;
            let (path, kind) = (e.path(), e.file_type()?);
            let rel = path.strip_prefix(root)?.to_string_lossy().into_owned();
            if kind.is_dir() {
                dirs.push(rel);
                todo.push(path);
            } else if kind.is_file() {
                files.insert(rel, Base64::encode_string(&std::fs::read(&path)?));
            }
        }
    }
    dirs.sort();
    Ok((files, dirs))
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
