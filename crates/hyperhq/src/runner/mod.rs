//! `hyperhq runner` (mac remote runner design 2026-11-20): the program on a remote machine (first
//! a macOS VM on the owner's Mac) that dials out to HyperHQ's front, takes runs of agents assigned
//! to it and runs their CLI there. It polls `runner/poll` (the poll is its heartbeat), fetches each
//! job, streams the CLI's output back, applies stops and chat input, uploads results and memory,
//! and reports the exit. Everything a run gets lives in `<home>/hyperhq`.
//!
//! The server relies on this contract (see the plan, slice S3): a job is ignored once running; control
//! messages are applied before new jobs start; a run is listed in every poll from its fetch until
//! its exit report was accepted; uploads come before the exit report.

mod job;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use base64ct::{Base64, Encoding};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::worker::runners::PROTOCOL;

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
    /// Without a successful poll for this long the runner stops its runs.
    #[serde(default = "default_lost_after")]
    lost_after_secs: u64,
}

/// What the runner knows about a run it took, from the fetch until its exit was reported.
struct Live {
    /// Chat input and the briefing for the CLI's stdin; `None` closes it.
    input: mpsc::UnboundedSender<Option<Vec<u8>>>,
    /// The CLI's process group once it runs.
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
    lost_after: Duration,
    http: reqwest::Client,
    runs: Mutex<HashMap<String, Live>>,
    /// Runs whose results or exit could not be sent yet: no new work until they are.
    pending: AtomicUsize,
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
            None => l.early = Some(sig),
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

    fn state(&self) -> Value {
        let runs: Vec<String> = self.lock().keys().cloned().collect();
        json!({
            "protocol": PROTOCOL,
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "home": self.home,
            // shortcut: no sandbox until slice S4 (Seatbelt); only a `dev` server gives such a runner work.
            "sandbox": {"ok": false, "detail": "started with --no-sandbox"},
            "runs": runs,
            "wait_ms": 25_000,
        })
    }

    async fn poll_loop(self: Arc<Self>) {
        let mut last_ok = Instant::now();
        let mut stopped = false;
        loop {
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
            // New jobs are registered first, so input sent with them is not lost; control is applied
            // before any of them starts (a KILL for an old run of the same task comes along).
            let mut fresh = Vec::new();
            if self.pending.load(Ordering::SeqCst) == 0 {
                for id in answer["jobs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    let mut g = self.lock();
                    if g.contains_key(id) {
                        continue;
                    }
                    let (tx, rx) = mpsc::unbounded_channel();
                    g.insert(
                        id.to_owned(),
                        Live {
                            input: tx,
                            pgid: None,
                            early: None,
                        },
                    );
                    fresh.push((id.to_owned(), rx));
                }
            }
            for msg in answer["control"].as_array().into_iter().flatten() {
                self.apply(msg);
            }
            for (id, rx) in fresh {
                let me = self.clone();
                tokio::spawn(async move {
                    if let Err(e) = job::run(&me, &id, rx).await {
                        tracing::error!(run = %id, "run failed: {e:#}");
                    }
                    me.lock().remove(&id);
                });
            }
        }
    }
}

/// Loads `<home>/hyperhq/runner.toml` and the token, removes what earlier runs left in
/// `runs/` (their secrets) and polls until killed.
pub async fn run(home: &Path, no_sandbox: bool) -> anyhow::Result<()> {
    anyhow::ensure!(
        no_sandbox,
        "this runner has no sandbox yet (Seatbelt comes in a later release): start it with \
         --no-sandbox only for tests, against a server with dev = true"
    );
    let data = home.join("hyperhq");
    let cfg_path = data.join("runner.toml");
    let cfg: RunnerToml =
        toml::from_str(&std::fs::read_to_string(&cfg_path).with_context(|| format!("reading {}", cfg_path.display()))?)
            .with_context(|| format!("parsing {}", cfg_path.display()))?;
    let token = std::fs::read_to_string(data.join("token"))
        .context("reading the runner token")?
        .trim()
        .to_owned();
    if let Ok(rd) = std::fs::read_dir(data.join("runs")) {
        for e in rd.flatten() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    let runner = Arc::new(Runner {
        server: cfg.server.trim_end_matches('/').to_owned(),
        token,
        data,
        home: home.to_owned(),
        claude: cfg.claude.unwrap_or_else(|| "claude".into()),
        exe: std::env::current_exe()?,
        lost_after: Duration::from_secs(cfg.lost_after_secs),
        http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        runs: Mutex::new(HashMap::new()),
        pending: AtomicUsize::new(0),
    });
    runner.poll_loop().await;
    Ok(())
}
