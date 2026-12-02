//! `hyperhq runner` (mac remote runner design 2026-11-20): the program on a remote machine (first
//! a macOS VM on the owner's Mac) that dials out to HyperHQ's front, takes runs of agents assigned
//! to it and runs their CLI there. It polls `runner/poll` (the poll is its heartbeat), fetches each
//! job, streams the CLI's output back, applies stops and chat input, uploads results and memory,
//! and reports the exit. Everything a run gets lives in `<home>/hyperhq`.
//!
//! The server relies on this contract (see the plan, slice S3): a job is ignored once running; control
//! messages are applied before new jobs start; a run is listed in every poll from its fetch until
//! its exit report was accepted; uploads come before the exit report.

mod cleanup;
mod job;
pub mod root;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use base64ct::{Base64, Encoding};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{RwLock, mpsc, watch};
use tokio::time::Instant;

use crate::worker::runners::PROTOCOL;

/// How long a stopping runner gives its CLIs after SIGTERM, and how long it takes in all. The
/// launcher kills it after 20 s, launchd the launcher after 30 s (`mac/launcher`).
const STOP_GRACE: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// The launcher's and the runner's output (`mac/launcher`); during an outage it grows by about a
/// line per second.
const LOG_MAX: u64 = 10 << 20;

/// Empties `runner.log` once it is too big. launchd keeps it open, so rotating it by renaming
/// (`newsyslog`) would not help.
fn trim_log(data: &Path) {
    let log = data.join("runner.log");
    if std::fs::symlink_metadata(&log).is_ok_and(|m| m.is_file() && m.len() > LOG_MAX) {
        let _ = std::fs::OpenOptions::new().write(true).truncate(true).open(&log);
    }
}

fn default_lost_after() -> u64 {
    120
}

/// `<home>/hyperhq/runner.toml`, written by `hyperhq mac setup`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunnerToml {
    /// The front's base URL, e.g. `https://hyperhq.example.ts.net`.
    server: String,
    /// The claude CLI to run (until the runner knows the pinned versions, slice S4).
    #[serde(default)]
    claude: Option<PathBuf>,
    /// The PATH runs get (see `run_path` for the default); the runner's own stays out of runs.
    #[serde(default)]
    path: Option<String>,
    /// Without a successful poll for this long the runner stops its runs.
    #[serde(default = "default_lost_after")]
    lost_after_secs: u64,
    /// After each run, end what it left running (macOS, see `cleanup`). Only for a machine that
    /// is the runner's own, such as the VM: it ends this user's other new processes as well.
    #[serde(default)]
    cleanup: bool,
}

/// A bare name in runner.toml would be looked up in the PATH of runs, which they can write to: a
/// `claude` planted there would get later runs' credentials.
fn check_claude(claude: Option<&Path>) -> anyhow::Result<()> {
    if let Some(p) = claude {
        anyhow::ensure!(
            p.is_absolute(),
            "claude in runner.toml must be an absolute path, not {}",
            p.display()
        );
    }
    Ok(())
}

/// The PATH of runs. It is their own: launchd gives the runner only the system folders, and what
/// runs can write (`~/.cargo/bin`, `~/Library/pnpm`) must never be in the runner's PATH, because
/// the runner starts programs outside the sandbox. In a run's PATH those two come last, so that
/// nothing a run leaves there takes the place of a system tool in a later run.
fn run_path(home: &Path, configured: Option<String>) -> String {
    configured.unwrap_or_else(|| {
        let home = home.display();
        format!(
            "/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:\
             /usr/bin:/bin:/usr/sbin:/sbin:{home}/.cargo/bin:{home}/Library/pnpm"
        )
    })
}

pub(super) type Input = mpsc::UnboundedReceiver<Option<Vec<u8>>>;

/// What the runner knows about a run, from the poll that offered it until its exit was reported.
struct Live {
    /// Chat input and the briefing for the CLI's stdin; `None` closes it. Kept from the offer
    /// on: the server sends each message once.
    input: mpsc::UnboundedSender<Option<Vec<u8>>>,
    /// The receiving end until a job task takes it.
    waiting: Option<Input>,
    /// A job task works on it (fetching, preparing, running or reporting).
    started: bool,
    /// The CLI's process group while it runs.
    pgid: Option<i32>,
    /// A signal that came before the CLI started: it never starts.
    early: Option<Signal>,
}

pub struct Runner {
    server: String,
    token: String,
    /// `<home>/hyperhq`
    data: PathBuf,
    home: PathBuf,
    claude: PathBuf,
    exe: PathBuf,
    /// The PATH of runs.
    run_path: String,
    lost_after: Duration,
    http: reqwest::Client,
    runs: Mutex<HashMap<String, Live>>,
    /// Runs whose results or exit could not be sent yet: no new work until they are.
    pending: AtomicUsize,
    /// The runner is being stopped; exit reports say so, and the server requeues those runs.
    stopping: watch::Sender<bool>,
    /// `Some` when runs go through Seatbelt: the `TMP` and `CACHE` profile parameters.
    sandbox: Option<(PathBuf, PathBuf)>,
    /// The self-check's verdict, reported in every poll.
    sandbox_ok: bool,
    sandbox_detail: String,
    /// `claude` is set in runner.toml: that CLI, whatever version the server pins.
    cli_fixed: bool,
    /// Started with `--no-sandbox` (tests): runs go without Seatbelt.
    no_sandbox: bool,
    /// With `cleanup` in runner.toml, on macOS only.
    cleanup: Option<cleanup::Cleanup>,
    /// Read: a run is active. Write: the cleanup works, and new runs wait for it.
    active: RwLock<()>,
    /// Held by the cleanup that works: another one waits for it instead of being skipped.
    cleaning: tokio::sync::Mutex<()>,
    /// Why the last cleanup did not finish: no new work until one does.
    unclean: Mutex<Option<String>>,
}

/// Where `hyperhq mac` installs the pinned CLI versions (root-owned).
pub(super) const CLI_ROOT: &str = "/usr/local/hyperhq/cli";

/// The CLI versions installed under `root` (`<version>/bin/claude`).
fn cli_versions(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("bin/claude").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Renders a profile for a scratch run under `data/selfcheck` and checks that `sandbox-exec`
/// lets it enter and write its own folder and refuses another run's and the token. Missing or
/// failing → no work.
fn self_check(data: &Path, dirs: &(PathBuf, PathBuf)) -> Result<(), String> {
    let home = data.join("selfcheck");
    let _ = std::fs::remove_dir_all(&home);
    let own = home.join("hyperhq/runs/check");
    let other = home.join("hyperhq/runs/other");
    for d in [&own, &other] {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let token = home.join("hyperhq/token");
    std::fs::write(&token, "secret").map_err(|e| e.to_string())?;
    let profile = own.join("profile.sb");
    let m = crate::run::sandbox::MacPaths {
        home: home.clone(),
        run_dir: own.clone(),
        work_dir: own.clone(),
        workdir: own.clone(),
        memory_dir: own.clone(),
        rw_paths: Vec::new(),
    };
    std::fs::write(&profile, crate::run::sandbox::seatbelt_profile(&m)).map_err(|e| e.to_string())?;
    let script = format!(
        "cd '{}' && /bin/pwd -P >/dev/null && echo ok > in && ! (echo no > '{}/out') 2>/dev/null && ! cat '{}' >/dev/null 2>&1",
        own.display(),
        other.display(),
        token.display()
    );
    let out = std::process::Command::new(SANDBOX_EXEC)
        .arg("-f")
        .arg(&profile)
        .args([
            "-D",
            &format!("TMP={}", dirs.0.display()),
            "-D",
            &format!("CACHE={}", dirs.1.display()),
        ])
        .args(["/bin/sh", "-c", &script])
        .output()
        .map_err(|e| format!("{SANDBOX_EXEC}: {e}"))?;
    let result = if !out.status.success() {
        Err(format!(
            "the self-check failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    } else if other.join("out").exists() || !own.join("in").exists() {
        Err("the self-check found the sandbox letting a run write another run's folder".into())
    } else {
        Ok(())
    };
    let _ = std::fs::remove_dir_all(&home);
    result
}

pub(super) const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// When `pid` started, as `ps` prints it: with the pid it names one process, because pids are
/// reused. `None` when it is gone.
fn started(pid: i32) -> Option<String> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// Notes the process group of a run's CLI in `pids/<run>`, which runs cannot write: a run can kill
/// the runner, and the next one must find the CLI that nobody watches any more.
pub(super) fn record_group(data: &Path, run: &str, pgid: i32) -> anyhow::Result<()> {
    let start = started(pgid).context("the CLI ended before it could be noted")?;
    job::private_dir(&data.join("pids"))?;
    // Renamed into place: a runner killed meanwhile leaves no half record.
    let new = data.join("pids").join(format!("{run}.new"));
    job::write_private(&new, format!("{pgid} {start}").as_bytes())?;
    std::fs::rename(&new, data.join("pids").join(run))?;
    Ok(())
}

pub(super) fn forget_group(data: &Path, run: &str) {
    let _ = std::fs::remove_file(data.join("pids").join(run));
}

/// The group and its leader's start time from a record. 0, 1 and negative numbers would signal
/// far more than one group.
fn parse_group(text: &str) -> Option<(i32, &str)> {
    let (pgid, start) = text.split_once(' ')?;
    let pgid = pgid.parse().ok().filter(|p| *p > 1)?;
    (!start.is_empty()).then_some((pgid, start))
}

/// Ends the CLIs an earlier runner left behind: every noted group whose leader is still the same
/// process.
// shortcut: misses processes in groups of their own and groups whose leader has ended; the
// cleanup after a run (slice S4b-2) has to end those.
fn end_leftover_groups(data: &Path) {
    for e in std::fs::read_dir(data.join("pids")).into_iter().flatten().flatten() {
        let text = std::fs::read_to_string(e.path()).unwrap_or_default();
        if let Some((pgid, start)) = parse_group(&text)
            && started(pgid).as_deref() == Some(start)
        {
            tracing::warn!(run = ?e.file_name(), pgid, "ending a CLI an earlier runner left behind");
            let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
        }
        let _ = std::fs::remove_file(e.path());
    }
}

/// The lock that keeps a second runner out: it would take jobs with the same token and wipe the
/// files of live runs. Held until the process ends, however it ends.
fn lock_runner(data: &Path) -> anyhow::Result<Flock<std::fs::File>> {
    let path = data.join("runner.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_, e)| match e {
        Errno::EWOULDBLOCK => anyhow::anyhow!("another runner is already running ({} is locked)", path.display()),
        e => anyhow::anyhow!("locking {}: {e}", path.display()),
    })
}

fn signal_of(name: &str) -> Signal {
    match name {
        "INT" => Signal::SIGINT,
        "TERM" => Signal::SIGTERM,
        _ => Signal::SIGKILL,
    }
}

impl Runner {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Live>> {
        self.runs.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/company/runner/{path}", self.server)
    }

    async fn post(&self, path: &str, body: &Value, timeout: Duration) -> anyhow::Result<reqwest::Response> {
        Ok(self
            .http
            .post(self.url(path))
            .bearer_auth(&self.token)
            .json(body)
            .timeout(timeout)
            .send()
            .await?)
    }

    fn signal(&self, run: &str, sig: Signal) {
        let mut g = self.lock();
        let Some(l) = g.get_mut(run) else { return };
        match l.pgid {
            // ESRCH: the group is gone already.
            Some(pgid) => {
                let _ = killpg(Pid::from_raw(pgid), sig);
            }
            // A kill for a job nobody started: the server gave it up.
            None if !l.started && sig == Signal::SIGKILL => {
                g.remove(run);
            }
            None => l.early = Some(sig),
        }
    }

    /// One poll answer: registers offered jobs (so input sent with them is kept), applies the
    /// control messages (before any job starts: a KILL for an old run of the same task comes
    /// along) and returns the jobs to start now; none while results still wait to go up.
    fn handle(&self, answer: &Value) -> Vec<(String, Input)> {
        let jobs: Vec<&str> = answer["jobs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        {
            let mut g = self.lock();
            for id in &jobs {
                g.entry((*id).to_owned()).or_insert_with(|| {
                    let (tx, rx) = mpsc::unbounded_channel();
                    Live {
                        input: tx,
                        waiting: Some(rx),
                        started: false,
                        pgid: None,
                        early: None,
                    }
                });
            }
        }
        for msg in answer["control"].as_array().into_iter().flatten() {
            self.apply(msg);
        }
        if self.pending.load(Ordering::SeqCst) > 0 || self.unclean().is_some() {
            return Vec::new();
        }
        let mut g = self.lock();
        jobs.iter()
            .filter_map(|id| {
                let l = g.get_mut(*id).filter(|l| !l.started)?;
                let rx = l.waiting.take()?;
                l.started = true;
                Some(((*id).to_owned(), rx))
            })
            .collect()
    }

    /// The fetch failed: the job waits for its next offer, with its input.
    fn release(&self, id: &str, rx: Input) {
        if let Some(l) = self.lock().get_mut(id) {
            l.waiting = Some(rx);
            l.started = false;
        }
    }

    fn apply(&self, msg: &Value) {
        let Some(run) = msg["run"].as_str() else { return };
        if let Some(sig) = msg["signal"].as_str() {
            self.signal(run, signal_of(sig));
        } else if let Some(input) = msg["input"].as_str() {
            if let (Some(l), Ok(bytes)) = (self.lock().get(run), Base64::decode_vec(input)) {
                let _ = l.input.send(Some(bytes));
            }
        } else if msg["eof"] == true
            && let Some(l) = self.lock().get(run)
        {
            let _ = l.input.send(None);
        }
    }

    /// Stops every run (SIGTERM, then SIGKILL after 10 s): the server is out of reach.
    fn stop_all(self: &Arc<Self>) {
        let ids: Vec<String> = self.lock().keys().cloned().collect();
        for id in &ids {
            self.signal(id, Signal::SIGTERM);
        }
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            for id in &ids {
                me.signal(id, Signal::SIGKILL);
            }
        });
    }

    fn unclean(&self) -> Option<String> {
        self.unclean.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn is_stopping(&self) -> bool {
        *self.stopping.borrow()
    }

    /// Ends what runs left behind, unless a run is active: the last one to end does it. Not while
    /// the runner stops, which has little time: the next runner does it when it starts.
    async fn clean_up(&self) {
        let Some(cleanup) = &self.cleanup else { return };
        let _one = self.cleaning.lock().await;
        let Ok(_idle) = self.active.try_write() else { return };
        let mut stopping = self.stopping.subscribe();
        let result = tokio::select! {
            biased;
            _ = stopping.wait_for(|s| *s) => return,
            r = cleanup.clean() => r,
        };
        let problem = result.err().map(|e| format!("the cleanup after a run failed: {e:#}"));
        if let Some(why) = &problem {
            tracing::error!("{why}; no new work until it succeeds");
        }
        *self.unclean.lock().unwrap_or_else(|p| p.into_inner()) = problem;
    }

    /// Ends every run and waits until they are reported. Nothing polls any more, so no new job
    /// comes in.
    // shortcut: a run still being cloned, or whose upload takes longer than `STOP_TIMEOUT`, is not
    // reported and counts as crashed; report it first if that happens often.
    async fn stop(&self) {
        self.stopping.send_replace(true);
        let begun = Instant::now();
        for (sig, until) in [(Signal::SIGTERM, STOP_GRACE), (Signal::SIGKILL, STOP_TIMEOUT)] {
            let ids: Vec<String> = self.lock().keys().cloned().collect();
            for id in &ids {
                self.signal(id, sig);
            }
            while self.lock().values().any(|l| l.started) {
                if begun.elapsed() >= until {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        let left = self.lock().values().filter(|l| l.started).count();
        if left > 0 {
            tracing::warn!(runs = left, "stopping without having reported every run");
        }
    }

    fn state(&self) -> Value {
        let runs: Vec<String> = self.lock().keys().cloned().collect();
        json!({
            "protocol": PROTOCOL,
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "home": self.home,
            "sandbox": {"ok": self.sandbox_ok, "detail": self.sandbox_detail},
            "cli_versions": cli_versions(Path::new(CLI_ROOT)),
            "cli_fixed": self.cli_fixed,
            "runs": runs,
            "blocked": self.unclean(),
            "wait_ms": 25_000,
        })
    }

    async fn poll_loop(self: Arc<Self>) {
        let mut last_ok = Instant::now();
        let mut stopped = false;
        loop {
            trim_log(&self.data);
            if self.unclean().is_some() {
                self.clean_up().await;
            }
            let asked = Instant::now();
            let answer = match self.post("poll", &self.state(), Duration::from_secs(40)).await {
                Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
                Ok(r) => {
                    tracing::warn!(status = %r.status(), "poll refused");
                    None
                }
                Err(e) => {
                    tracing::warn!("poll failed: {e:#}");
                    None
                }
            };
            let Some(answer) = answer else {
                if last_ok.elapsed() > self.lost_after && !stopped {
                    tracing::warn!("no answer from HyperHQ for {:?}: stopping the runs", self.lost_after);
                    self.stop_all();
                    stopped = true;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            };
            last_ok = Instant::now();
            stopped = false;
            for (id, rx) in self.handle(&answer) {
                let me = self.clone();
                tokio::spawn(async move {
                    match job::run(&me, &id, rx).await {
                        Ok(()) => {
                            me.lock().remove(&id);
                        }
                        Err((e, rx)) => {
                            tracing::warn!(run = %id, "fetching the job failed: {e:#}");
                            me.release(&id, rx);
                        }
                    }
                });
            }
            // An answer that came at once (work waiting, a kill) must not turn into a busy loop.
            if asked.elapsed() < Duration::from_millis(500) {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
}

/// Returns once `launcher` is no longer this process's parent: it ended without stopping the
/// runner, and launchd starts another one, with a runner of its own. Never without a launcher.
async fn launcher_gone(launcher: Option<i32>) {
    let Some(pid) = launcher else {
        return std::future::pending().await;
    };
    while nix::unistd::getppid().as_raw() == pid {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Loads `<home>/hyperhq/runner.toml` and the token, removes what earlier runs left in
/// `runs/` (their secrets) and `clones/`, and polls until `shutdown` or until
/// the launcher is gone. Then it ends and reports its runs.
pub async fn run(
    home: &Path,
    no_sandbox: bool,
    launcher: Option<i32>,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    // Seatbelt matches real paths only (`/tmp` is `/private/tmp`); the server renders the
    // profiles from the home reported here.
    let home = &home
        .canonicalize()
        .with_context(|| format!("the home folder {}", home.display()))?;
    let data = home.join("hyperhq");
    std::fs::create_dir_all(&data).with_context(|| format!("creating {}", data.display()))?;
    // Before anything else: below, what earlier runs left behind is ended and deleted.
    let _lock = lock_runner(&data)?;
    end_leftover_groups(&data);
    // Every run goes through Seatbelt unless told otherwise; a runner whose sandbox fails its
    // self-check says so and gets no work (and refuses any it gets).
    let (sandbox, sandbox_ok, sandbox_detail) = if no_sandbox {
        (None, false, "started with --no-sandbox".to_owned())
    } else {
        match crate::run::sandbox::darwin_dirs()
            .map_err(|e| format!("{e:#}"))
            .and_then(|d| self_check(&data, &d).map(|()| d))
        {
            Ok(d) => (Some(d), true, "seatbelt".to_owned()),
            Err(e) => {
                tracing::error!("the sandbox does not work here, so this runner takes no work: {e}");
                (None, false, e)
            }
        }
    };
    let cfg_path = data.join("runner.toml");
    let cfg: RunnerToml =
        toml::from_str(&std::fs::read_to_string(&cfg_path).with_context(|| format!("reading {}", cfg_path.display()))?)
            .with_context(|| format!("parsing {}", cfg_path.display()))?;
    check_claude(cfg.claude.as_deref())?;
    let token = std::fs::read_to_string(data.join("token"))
        .context("reading the runner token")?
        .trim()
        .to_owned();
    for dir in ["runs", "clones"] {
        for e in std::fs::read_dir(data.join(dir)).into_iter().flatten().flatten() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    let exe = std::env::current_exe()?;
    let cleanup = (cfg.cleanup && cfg!(target_os = "macos")).then(|| cleanup::Cleanup::new(&data, &exe, launcher));
    let runner = Arc::new(Runner {
        server: cfg.server.trim_end_matches('/').to_owned(),
        token,
        data,
        home: home.to_owned(),
        cli_fixed: cfg.claude.is_some(),
        claude: cfg.claude.unwrap_or_else(|| "claude".into()),
        exe,
        run_path: run_path(home, cfg.path),
        lost_after: Duration::from_secs(cfg.lost_after_secs),
        http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        runs: Mutex::new(HashMap::new()),
        pending: AtomicUsize::new(0),
        stopping: watch::Sender::new(false),
        sandbox,
        sandbox_ok,
        sandbox_detail,
        no_sandbox,
        cleanup,
        active: RwLock::new(()),
        cleaning: Default::default(),
        unclean: Mutex::new(None),
    });
    let work = async {
        // What the runs of an earlier runner left behind.
        runner.clean_up().await;
        runner.clone().poll_loop().await
    };
    tokio::select! {
        _ = work => {}
        _ = shutdown => tracing::info!("stopping"),
        _ = launcher_gone(launcher) => tracing::warn!("the launcher is gone: stopping"),
    }
    runner.stop().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runner() -> Runner {
        Runner {
            server: "http://x".into(),
            token: "t".into(),
            data: "/nowhere".into(),
            home: "/nowhere".into(),
            claude: "claude".into(),
            exe: "/bin/hyperhq".into(),
            run_path: "/usr/bin:/bin".into(),
            lost_after: Duration::from_secs(120),
            http: reqwest::Client::new(),
            runs: Mutex::new(HashMap::new()),
            pending: AtomicUsize::new(0),
            stopping: watch::Sender::new(false),
            sandbox: None,
            sandbox_ok: false,
            sandbox_detail: String::new(),
            cli_fixed: true,
            no_sandbox: true,
            cleanup: None,
            active: RwLock::new(()),
            cleaning: Default::default(),
            unclean: Mutex::new(None),
        }
    }

    #[test]
    fn input_for_a_job_waiting_behind_uploads_is_kept() {
        let r = runner();
        r.pending.store(1, Ordering::SeqCst);
        let brief = Base64::encode_string(b"brief");
        let answer = json!({"jobs": ["r1"], "control": [{"run": "r1", "input": brief}, {"run": "r1", "eof": true}]});
        assert!(r.handle(&answer).is_empty(), "no new work while results wait to go up");
        assert!(
            r.state()["runs"].as_array().unwrap().contains(&json!("r1")),
            "listed from the offer on"
        );
        r.pending.store(0, Ordering::SeqCst);
        let mut started = r.handle(&json!({"jobs": ["r1"], "control": []}));
        assert_eq!(started.len(), 1);
        let (id, mut rx) = started.remove(0);
        assert_eq!(id, "r1");
        assert_eq!(rx.try_recv().unwrap(), Some(b"brief".to_vec()));
        assert_eq!(rx.try_recv().unwrap(), None, "then the end of stdin");
        assert!(
            r.handle(&json!({"jobs": ["r1"], "control": []})).is_empty(),
            "started once"
        );
        r.release("r1", rx);
        assert_eq!(
            r.handle(&json!({"jobs": ["r1"], "control": []})).len(),
            1,
            "a failed fetch starts again"
        );
    }

    #[test]
    fn a_kill_for_a_job_not_started_drops_it() {
        let r = runner();
        r.pending.store(1, Ordering::SeqCst);
        r.handle(&json!({"jobs": ["r1"], "control": []}));
        r.handle(&json!({"jobs": [], "control": [{"run": "r1", "signal": "KILL"}]}));
        assert!(
            r.state()["runs"].as_array().unwrap().is_empty(),
            "the server gave it up"
        );
    }

    /// A `hyperhq-procs` that lists only launchd and this test, and while `dir/helper` exists also
    /// root's helper and its command. Use it without notes: nothing is signalled then.
    fn write_procs(dir: &Path, exe: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let script = format!(
            r#"#!/bin/sh
printf '[{{"pid":1,"ppid":0,"uid":0,"start":"1.0"}},{{"pid":{me},"ppid":1,"uid":501,"start":"1.0"}}'
if [ -e '{dir}/helper' ]; then
  printf ',{{"pid":2000000000,"ppid":1,"uid":0,"start":"1.0","path":"{exe}"}}'
  printf ',{{"pid":2000000001,"ppid":2000000000,"uid":0,"start":"2.0","path":"/bin/sh"}}'
fi
echo ']'
if [ -e '{dir}/slow' ]; then
  rm '{dir}/slow'
  : > '{dir}/looked'
  sleep 1
fi
"#,
            me = std::process::id(),
            dir = dir.display(),
            exe = exe.display()
        );
        let procs = dir.join("hyperhq-procs");
        std::fs::write(&procs, script).unwrap();
        std::fs::set_permissions(&procs, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn only_a_too_big_log_is_emptied() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("runner.log");
        for (size, left) in [(100, 100), (LOG_MAX + 1, 0)] {
            std::fs::File::create(&log).unwrap().set_len(size).unwrap();
            trim_log(d.path());
            assert_eq!(log.metadata().unwrap().len(), left);
        }
    }

    #[tokio::test]
    async fn a_cleanup_that_failed_keeps_new_work_out() {
        let d = tempfile::tempdir().unwrap();
        let mut r = runner();
        // A note and no tool to list the processes with: the cleanup cannot do anything.
        std::fs::create_dir(d.path().join("baselines")).unwrap();
        let note = d.path().join("baselines/r0");
        std::fs::write(
            &note,
            r#"{"at":{"secs_since_epoch":1,"nanos_since_epoch":0},"procs":[],"booted":null}"#,
        )
        .unwrap();
        r.cleanup = Some(cleanup::Cleanup::new(d.path(), &d.path().join("hyperhq"), None));
        let answer = json!({"jobs": ["r1"], "control": []});

        let running = r.active.read().await;
        r.clean_up().await;
        assert!(r.unclean().is_none(), "not tried while a run is active");
        drop(running);

        r.clean_up().await;
        let why = r.state()["blocked"].as_str().unwrap().to_owned();
        assert!(why.contains("listing the processes"), "{why}");
        assert!(r.handle(&answer).is_empty(), "no new work");

        std::fs::remove_file(note).unwrap();
        r.clean_up().await;
        assert!(
            !r.state()["blocked"].is_null(),
            "without the list, an approved command may still run"
        );
        write_procs(d.path(), &d.path().join("hyperhq"));
        r.clean_up().await;
        assert!(r.state()["blocked"].is_null());
        assert_eq!(r.handle(&answer).len(), 1);
    }

    #[tokio::test]
    async fn a_command_that_starts_before_the_exit_report_arrives_keeps_new_work_out() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        let exe = dir.join("hyperhq");
        std::fs::write(&exe, "").unwrap();
        write_procs(&dir, &exe);

        let mut r = runner();
        r.cleanup = Some(cleanup::Cleanup::new(&dir, &exe, None));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        r.server = format!("http://{}", listener.local_addr().unwrap());
        let r = Arc::new(r);
        let answer = json!({"jobs": ["r2"], "control": []});
        let (me, helper, offer) = (r.clone(), dir.join("helper"), answer.clone());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let during = seen.clone();
        // Checked after the report, which would retry a failed answer for ever.
        let exit = move || async move {
            // The cleanup is over; the helper starts its command only now.
            std::fs::write(&helper, "").unwrap();
            let state = (me.unclean(), me.handle(&offer).len());
            during.lock().unwrap().push(state);
            axum::http::StatusCode::NO_CONTENT
        };
        let app = axum::Router::new().route("/api/company/runner/runs/r1/exit", axum::routing::post(exit));
        tokio::spawn(async move { axum::serve(listener, app).await });

        let exit = json!({"code": 0});
        tokio::time::timeout(Duration::from_secs(60), job::report(&r, "r1", &json!({}), &exit))
            .await
            .expect("the report ends");
        assert_eq!(
            *seen.lock().unwrap(),
            [(None, 0)],
            "clean, but no new work before the check after the report"
        );
        assert_eq!(r.pending.load(Ordering::SeqCst), 0);
        for _ in 0..2 {
            let why = r.state()["blocked"].as_str().unwrap_or_default().to_owned();
            assert!(why.contains("an approved command is still running"), "{why}");
            assert!(r.handle(&answer).is_empty(), "no new work");
            r.clean_up().await;
        }
        std::fs::remove_file(dir.join("helper")).unwrap();
        r.clean_up().await;
        assert_eq!(r.handle(&answer).len(), 1);
    }

    #[tokio::test]
    async fn a_second_look_waits_for_the_cleanup_that_is_going_on() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        let exe = dir.join("hyperhq");
        std::fs::write(&exe, "").unwrap();
        write_procs(&dir, &exe);
        let mut r = runner();
        r.cleanup = Some(cleanup::Cleanup::new(&dir, &exe, None));
        let r = Arc::new(r);

        std::fs::write(dir.join("slow"), "").unwrap();
        let me = r.clone();
        let first = tokio::spawn(async move { me.clean_up().await });
        while !dir.join("looked").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The first one has its list already; the helper starts its command only now.
        std::fs::write(dir.join("helper"), "").unwrap();
        r.clean_up().await;
        first.await.unwrap();
        let why = r.unclean().unwrap_or_default();
        assert!(why.contains("an approved command is still running"), "{why}");
    }

    #[tokio::test]
    async fn a_stopping_runner_leaves_the_cleanup_to_the_next_one() {
        let d = tempfile::tempdir().unwrap();
        let mut r = runner();
        std::fs::create_dir(d.path().join("baselines")).unwrap();
        std::fs::write(d.path().join("baselines/r0"), "damaged").unwrap();
        r.cleanup = Some(cleanup::Cleanup::new(d.path(), &d.path().join("hyperhq"), None));
        r.stopping.send_replace(true);
        r.clean_up().await;
        assert!(d.path().join("baselines/r0").exists());
        assert!(r.unclean().is_none());
    }

    #[test]
    fn runs_get_a_path_of_their_own() {
        let path = run_path(Path::new("/Users/admin"), None);
        let dirs: Vec<&str> = path.split(':').collect();
        assert!(
            // What runs can write comes last: it must not shadow a system tool in a later run.
            dirs.ends_with(&["/Users/admin/.cargo/bin", "/Users/admin/Library/pnpm"]),
            "{path}"
        );
        assert!(
            dirs.contains(&"/opt/homebrew/bin") && dirs.contains(&"/usr/bin"),
            "{path}"
        );
        assert_eq!(run_path(Path::new("/Users/admin"), Some("/a:/b".into())), "/a:/b");
    }

    #[test]
    fn only_a_real_group_is_read_from_a_record() {
        assert_eq!(
            parse_group("42 Mon Jan  1 00:00:00 2001"),
            Some((42, "Mon Jan  1 00:00:00 2001"))
        );
        // 0, 1 and negative numbers would signal far more than one group.
        for bad in ["0 x", "1 x", "-5 x", "x y", "42", "42 ", ""] {
            assert_eq!(parse_group(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_configured_cli_is_an_absolute_path() {
        assert!(check_claude(None).is_ok());
        assert!(check_claude(Some(Path::new("/opt/claude/bin/claude"))).is_ok());
        for bare in ["claude", "bin/claude", "./claude"] {
            let e = check_claude(Some(Path::new(bare))).unwrap_err();
            assert!(e.to_string().contains("absolute path"), "{e}");
        }
    }

    #[test]
    fn a_recorded_group_with_another_start_time_is_left_alone() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        let d = tempfile::tempdir().unwrap();
        let sleeper = || {
            let mut c = std::process::Command::new("/bin/sleep");
            c.arg("30").process_group(0).spawn().unwrap()
        };
        let (mut ours, mut reused) = (sleeper(), sleeper());
        record_group(d.path(), "r1", ours.id() as i32).unwrap();
        record_group(d.path(), "r2", reused.id() as i32).unwrap();
        // The pid of r2 went to another process since.
        let file = d.path().join("pids/r2");
        let text = std::fs::read_to_string(&file).unwrap();
        let (pgid, _) = text.split_once(' ').unwrap();
        std::fs::write(&file, format!("{pgid} Mon Jan  1 00:00:00 2001")).unwrap();
        std::fs::write(d.path().join("pids/bad"), "x").unwrap();
        end_leftover_groups(d.path());
        assert_eq!(ours.wait().unwrap().signal(), Some(9), "the leftover group ends");
        assert!(reused.try_wait().unwrap().is_none(), "the other process goes on");
        assert_eq!(std::fs::read_dir(d.path().join("pids")).unwrap().count(), 0);
        reused.kill().unwrap();
        reused.wait().unwrap();
    }
}
