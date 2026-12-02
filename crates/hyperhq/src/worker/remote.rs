//! The server's side of remote runs (mac remote runner design 2026-11-20): which run went to which
//! runner, what each runner still has to fetch, and the pipes of every live remote run.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use base64ct::{Base64, Encoding};
use nix::sys::signal::Signal;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::{Notify, oneshot};

use super::runners::Runner;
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
    /// A signal went out already (a stop has begun).
    signalled: bool,
    /// Polls in a row that did not list the fetched run.
    missed: u8,
    since_ms: i64,
}

#[derive(Default)]
struct Inner {
    /// run id → the runner it went to.
    picks: HashMap<String, String>,
    outbox: HashMap<String, Outbox>,
    live: HashMap<String, Live>,
    /// runner → its root helper process and the newest poll seen from it.
    root_polls: HashMap<String, (String, u64)>,
    /// Root helper processes another one replaced.
    root_old: HashSet<String>,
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

    /// Records poll `seq` of root helper process `helper`. False: the poll is older than one
    /// seen before and counts for nothing.
    // shortcut: kept in memory, and a process unseen so far counts as the newest: a poll delayed
    // across a restart of the helper and sent by it before its first one would pass. One id stays
    // per replaced process until the worker restarts.
    pub fn root_poll(&self, runner: &str, helper: &str, seq: u64) -> bool {
        let mut g = self.lock();
        let g = &mut *g;
        match g.root_polls.get(runner) {
            _ if g.root_old.contains(helper) => return false,
            Some((last, n)) if last == helper && seq < *n => return false,
            Some((last, _)) if last != helper => {
                g.root_old.insert(last.clone());
            }
            _ => {}
        }
        g.root_polls.insert(runner.to_owned(), (helper.to_owned(), seq));
        true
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
        usable: &dyn Fn(&Runner) -> bool,
    ) -> Option<String> {
        let mut g = self.lock();
        let busy = |g: &Inner, name: &str| g.picks.values().filter(|r| *r == name).count() as u32;
        let best = runners
            .iter()
            .filter(|r| match bound {
                Some(b) => r.name == b,
                None => label.is_some_and(|l| r.has_label(l)),
            })
            .filter(|r| usable(r))
            .map(|r| (busy(&g, &r.name), r))
            .filter(|(n, r)| *n < r.room())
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
                    signalled: false,
                    missed: 0,
                    since_ms: crate::db::now_ms(),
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
            loop {
                let msg = match stdin_r.read(&mut buf).await {
                    Ok(n) if n > 0 => json!({"run": run, "input": Base64::encode_string(&buf[..n])}),
                    // The supervisor closed stdin (a task run's briefing is complete, a chat
                    // closed): the CLI there must see the end too.
                    _ => json!({"run": run, "eof": true}),
                };
                let eof = msg["eof"] == true;
                me.lock().push(&to, msg);
                me.notify.notify_waiters();
                if eof {
                    break;
                }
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
                            runner_stopped: false,
                        },
                    );
                    return;
                }
                if let Some(l) = g.live.get_mut(&run) {
                    l.signalled = true;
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
                // Jobs stay offered until fetched: an answer lost on the way (a half-open
                // connection after sleep) must not lose the run.
                if let Some(o) = g.outbox.get_mut(runner)
                    && (!o.jobs.is_empty() || !o.control.is_empty())
                {
                    return (o.jobs.clone(), std::mem::take(&mut o.control));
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
        let job = l.job.clone();
        if let Some(o) = g.outbox.get_mut(runner) {
            o.jobs.retain(|j| j != run);
        }
        Some(job)
    }

    /// The folder a live run works in, as its VM sees it.
    pub fn workdir(&self, run: &str) -> Option<String> {
        self.lock().live.get(run)?.job["workdir"].as_str().map(str::to_owned)
    }

    /// Whether a run is being stopped, its exit was reported, or it is not live at all.
    pub fn ending(&self, run: &str) -> bool {
        self.lock()
            .live
            .get(run)
            .is_none_or(|l| l.signalled || l.exit.is_none())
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

    /// What a poll says the runner is running. A fetched run it does not list in two polls in a
    /// row ended without an exit report (one poll may have been built before the fetch): it ends
    /// here as a crash. A run it lists that is not live here (the worker restarted, or the run
    /// was given up) is killed there.
    pub fn reported(&self, runner: &str, runs: &[String]) {
        let mut g = self.lock();
        let mut gone = Vec::new();
        for (id, l) in g
            .live
            .iter_mut()
            .filter(|(_, l)| l.runner == runner && l.fetched && l.exit.is_some())
        {
            if runs.contains(id) {
                l.missed = 0;
            } else {
                l.missed += 1;
                if l.missed >= 2 {
                    gone.push(id.clone());
                }
            }
        }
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

    /// The runner went quiet: its live runs can no longer be signalled, so the next signal of
    /// each ends it here. A run whose stop began already ends now (its signals went nowhere).
    /// Returns the others, for the scheduler to stop as `HostLost`.
    pub fn lose(&self, runner: &str) -> Vec<String> {
        self.lose_where(|_, l| l.runner == runner)
    }

    /// Like `lose`, for runs whose job no runner fetched since `before_ms`.
    pub fn lose_unfetched(&self, before_ms: i64) -> Vec<String> {
        self.lose_where(|_, l| !l.fetched && l.since_ms < before_ms)
    }

    fn lose_where(&self, pick: impl Fn(&str, &Live) -> bool) -> Vec<String> {
        let mut g = self.lock();
        let ids: Vec<String> = g
            .live
            .iter()
            .filter(|(id, l)| l.exit.is_some() && !l.lost && pick(id, l))
            .map(|(id, _)| id.clone())
            .collect();
        let mut stop = Vec::new();
        for id in ids {
            let l = g.live.get_mut(&id).expect("listed above");
            l.lost = true;
            if l.signalled {
                g.end(
                    &id,
                    Exit {
                        code: None,
                        signal: Some(Signal::SIGKILL as i32),
                        runner_stopped: false,
                    },
                );
            } else {
                stop.push(id);
            }
        }
        stop
    }

    /// The worker stops: every remote run is told to end (best effort) and ends here at its next
    /// signal, whether its runner answers or not.
    pub fn shutdown(&self) {
        let mut g = self.lock();
        let live: Vec<(String, String)> = g.live.iter().map(|(id, l)| (id.clone(), l.runner.clone())).collect();
        for (id, runner) in live {
            g.push(&runner, json!({"run": id, "signal": "KILL"}));
            if let Some(l) = g.live.get_mut(&id) {
                l.lost = true;
            }
        }
        drop(g);
        self.notify.notify_waiters();
    }

    /// Drops a finished run: its pick, its pipes and its unfetched job. Control messages stay:
    /// a stop or kill sent at the end must still reach the runner.
    pub fn forget(&self, run_id: &str) {
        let mut g = self.lock();
        g.picks.remove(run_id);
        if let Some(l) = g.live.remove(run_id)
            && let Some(o) = g.outbox.get_mut(&l.runner)
        {
            o.jobs.retain(|j| j != run_id);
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
    // `results` sat in a task folder agents could write before the task moved to a runner.
    if std::fs::symlink_metadata(base).is_ok_and(|m| !m.is_dir()) {
        return Ok(Err(PartError::NotPlain));
    }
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
    use std::os::unix::fs::OpenOptionsExt;
    let nofollow = nix::fcntl::OFlag::O_NOFOLLOW.bits();
    let mut f = if offset == 0 {
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(nofollow)
            .open(&at)?
    } else {
        let f = std::fs::OpenOptions::new()
            .append(true)
            .custom_flags(nofollow)
            .open(&at)?;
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
    fn agents_may_sudo_leaves_room_for_one_run() {
        let b = Board::default();
        let mut mac = crate::worker::runners::tests::ready("mac", &[], 0);
        mac.max_runs = 3;
        let claim = |run: &str, mac: &Runner| b.claim(run, std::slice::from_ref(mac), Some("mac"), None, &|_| true);
        assert!(claim("a", &mac).is_some());
        mac.sudo = true;
        assert!(claim("b", &mac).is_none());
        b.release("a");
        assert!(claim("b", &mac).is_some());
        mac.sudo = false;
        assert!(claim("c", &mac).is_some() && claim("d", &mac).is_some());
        assert!(claim("e", &mac).is_none(), "the stored number counts again");
    }

    #[test]
    fn claim_respects_label_bound_max_runs_and_usable() {
        let now = crate::db::now_ms();
        let ok = |r: &Runner| crate::worker::runners::usable(r, now, false, None).is_ok();
        let b = Board::default();
        let mut a = ready("a", &["xcode"], now);
        a.max_runs = 2;
        let rs = vec![a, ready("b", &["xcode"], now), ready("c", &[], now)];
        assert_eq!(b.claim("r1", &rs, Some("xcode"), None, &ok).as_deref(), Some("a"));
        assert_eq!(
            b.claim("r2", &rs, Some("xcode"), None, &ok).as_deref(),
            Some("b"),
            "least busy"
        );
        assert_eq!(b.claim("r3", &rs, Some("xcode"), None, &ok).as_deref(), Some("a"));
        assert_eq!(b.claim("r4", &rs, Some("xcode"), None, &ok), None, "all full");
        assert_eq!(
            b.claim("r5", &rs, Some("c"), None, &ok).as_deref(),
            Some("c"),
            "a name is a label"
        );
        b.release("r2");
        assert_eq!(b.in_use("b"), 0);
        assert_eq!(
            b.claim("r6", &rs, None, Some("b"), &ok).as_deref(),
            Some("b"),
            "bound, no label"
        );
        b.release("r6");
        assert_eq!(
            b.claim("r7", &rs, Some("xcode"), Some("c"), &ok),
            None,
            "bound wins over the label"
        );
        assert_eq!(b.claim("r8", &rs, None, None, &ok), None);
        let mut off = rs.clone();
        off[1].paused = true;
        assert_eq!(
            b.claim("r9", &off, Some("xcode"), None, &ok),
            None,
            "a is full, b paused"
        );
        assert_eq!(b.runner_of("r1").as_deref(), Some("a"));
    }

    #[tokio::test]
    async fn an_unfetched_job_stays_offered_and_stdin_ends_with_eof() {
        use tokio::io::AsyncWriteExt;
        let b = Board::default();
        let mut p = b.start_remote("r1", "mac", json!({"run": "r1"}));
        assert_eq!(b.take("mac", Duration::ZERO).await.0, ["r1"]);
        assert_eq!(
            b.take("mac", Duration::ZERO).await.0,
            ["r1"],
            "offered again until fetched"
        );
        assert!(b.bundle("mac", "r1").is_some());
        assert!(b.take("mac", Duration::ZERO).await.0.is_empty());
        p.stdin.write_all(b"brief").await.unwrap();
        drop(p.stdin);
        let mut control = Vec::new();
        for _ in 0..20 {
            control.extend(b.take("mac", Duration::from_millis(100)).await.1);
            if control.iter().any(|c| c["eof"] == true) {
                break;
            }
        }
        assert_eq!(
            control.last().unwrap(),
            &json!({"run": "r1", "eof": true}),
            "{control:?}"
        );
        assert!(control.iter().any(|c| c["input"].is_string()));
    }
}
