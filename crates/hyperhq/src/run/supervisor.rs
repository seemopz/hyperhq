//! Spawns one run, watches its stream and stops it cleanly.
//!
//! Stop sequence (spec §6.2): SIGINT to the process group, SIGTERM after a grace period, SIGKILL
//! after another. Whatever is left in the group when the CLI exits is killed, so tools that
//! backgrounded something do not outlive the run.

use std::collections::HashSet;
use std::process::Stdio;
use std::time::Duration;

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::watch;
use tokio::time::Instant;

use super::outcome::{RunReport, StopReason};
use crate::adapter::{RunSpec, RuntimeAdapter};
use crate::stream::{MAX_EVENT_BYTES, StreamEvent, parse_line};

#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    pub silence: Option<Duration>,
    pub max_run: Option<Duration>,
    pub sigint_grace: Duration,
    pub sigterm_grace: Duration,
}

impl Timeouts {
    /// `0` minutes means off (spec §6.3).
    pub fn from_minutes(silence_min: u32, max_run_min: u32) -> Self {
        let mins = |m: u32| (m > 0).then(|| Duration::from_secs(u64::from(m) * 60));
        Timeouts {
            silence: mins(silence_min),
            max_run: mins(max_run_min),
            sigint_grace: Duration::from_secs(20),
            sigterm_grace: Duration::from_secs(10),
        }
    }
}

/// Hang detection. The silence timer is paused while a tool call is in flight (spec §6.9);
/// the maximum run time always applies. Monotonic time only.
pub struct Watchdog {
    silence: Option<Duration>,
    max_deadline: Option<Instant>,
    last_line: Instant,
    open_tools: HashSet<String>,
}

impl Watchdog {
    pub fn new(t: &Timeouts) -> Self {
        let now = Instant::now();
        Watchdog {
            silence: t.silence,
            max_deadline: t.max_run.map(|d| now + d),
            last_line: now,
            open_tools: HashSet::new(),
        }
    }

    pub fn on_line(&mut self, ev: &StreamEvent) {
        self.last_line = Instant::now();
        match ev {
            StreamEvent::Assistant { tool_uses, .. } => self.open_tools.extend(tool_uses.iter().cloned()),
            StreamEvent::User { tool_results } => {
                for id in tool_results {
                    self.open_tools.remove(id);
                }
            }
            _ => {}
        }
    }

    pub fn deadline(&self) -> Option<(Instant, StopReason)> {
        let silence = match (self.silence, self.open_tools.is_empty()) {
            (Some(s), true) => Some((self.last_line + s, StopReason::Silence)),
            _ => None,
        };
        let max = self.max_deadline.map(|d| (d, StopReason::MaxRuntime));
        [silence, max].into_iter().flatten().min_by_key(|(d, _)| *d)
    }
}

/// Reads one line, keeping at most `cap` bytes of it. Cancel-safe: partial data stays in `buf`;
/// the caller clears `buf` after handling a complete line. Returns false at EOF with nothing read.
async fn read_line_capped<R: AsyncBufRead + Unpin>(r: &mut R, buf: &mut Vec<u8>, cap: usize) -> std::io::Result<bool> {
    loop {
        let available = r.fill_buf().await?;
        if available.is_empty() {
            return Ok(!buf.is_empty());
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let chunk = &available[..newline.unwrap_or(available.len())];
        let room = cap.saturating_sub(buf.len());
        buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
        let consumed = newline.map_or(available.len(), |i| i + 1);
        r.consume(consumed);
        if newline.is_some() {
            return Ok(true);
        }
    }
}

fn signal_group(pgid: i32, sig: Signal) {
    // ESRCH just means the group is already gone.
    let _ = killpg(Pid::from_raw(pgid), sig);
}

const STDERR_TAIL: usize = 16 * 1024;

/// How long a run waits, after a turn ended, for the CLI to confirm messages it was sent during
/// that turn. Past it, stdin closes and those messages count as not delivered.
pub const STEER_ACK_GRACE: Duration = Duration::from_secs(30);

/// One stream-json user message for the CLI's stdin (`--input-format stream-json`).
pub fn user_line(text: &str, uuid: Option<&str>) -> Vec<u8> {
    let mut v = serde_json::json!({"type": "user", "message": {"role": "user", "content": text}});
    if let Some(id) = uuid {
        v["uuid"] = id.into();
    }
    let mut line = v.to_string().into_bytes();
    line.push(b'\n');
    line
}

/// A message for a running task run (steer, spec §6.4). `ack` gets true once the CLI echoed it
/// back (`--replay-user-messages`), false if it never did before stdin closed or the run ended.
#[derive(Debug)]
pub struct Steer {
    pub text: String,
    pub ack: tokio::sync::oneshot::Sender<bool>,
}

/// What goes to the run's stdin besides the briefing.
pub enum Input {
    /// Nothing: stdin closes after the briefing (plain text).
    None,
    /// Live chat: every line sent is forwarded; dropping the sender closes stdin.
    Chat(tokio::sync::mpsc::Receiver<Vec<u8>>),
    /// A task run in stream-json: the briefing is the first user message, steered messages
    /// follow. Stdin closes once a turn ended with every message confirmed (the CLI then exits),
    /// when the run is stopping, or `STEER_ACK_GRACE` after a turn ended with some unconfirmed.
    Steer(tokio::sync::mpsc::Receiver<Steer>),
}

/// The steer side of a task run's stdin, driven by the supervisor's loop.
struct Steering {
    rx: Option<tokio::sync::mpsc::Receiver<Steer>>,
    /// Lines for the stdin writer; `None` once stdin is closed.
    writer: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
    /// Written, not yet echoed: (uuid, text, ack).
    pending: Vec<(String, String, tokio::sync::oneshot::Sender<bool>)>,
    /// A turn ended with messages unconfirmed: stdin closes at this time.
    close_at: Option<Instant>,
}

impl Steering {
    fn send(&mut self, m: Steer, stopping: bool) {
        let Some(w) = self.writer.as_ref().filter(|_| !stopping) else {
            let _ = m.ack.send(false);
            return;
        };
        let uuid = crate::db::new_id();
        if w.try_send(user_line(&m.text, Some(&uuid))).is_err() {
            let _ = m.ack.send(false);
            return;
        }
        self.pending.push((uuid, m.text, m.ack));
    }

    fn see(&mut self, ev: &StreamEvent) {
        match ev {
            StreamEvent::UserText { uuid, text } => {
                let hit = self
                    .pending
                    .iter()
                    .position(|(u, t, _)| uuid.as_deref() == Some(u.as_str()) || text.as_deref() == Some(t.as_str()));
                if let Some(i) = hit {
                    let (_, _, ack) = self.pending.remove(i);
                    let _ = ack.send(true);
                    if self.pending.is_empty() {
                        self.close_at = None;
                    }
                }
            }
            // A turn ended. With nothing unconfirmed the run is done: closing stdin ends the CLI
            // after it finished what it read. Otherwise the CLI gets a moment to confirm.
            StreamEvent::Result(_) => {
                if self.pending.is_empty() {
                    self.close();
                } else if self.close_at.is_none() {
                    self.close_at = Some(Instant::now() + STEER_ACK_GRACE);
                }
            }
            _ => {}
        }
    }

    /// Closes stdin; whatever was not confirmed by now counts as not delivered.
    fn close(&mut self) {
        self.writer = None;
        self.close_at = None;
        for (_, _, ack) in self.pending.drain(..) {
            let _ = ack.send(false);
        }
    }

    /// The run ended: also refuse whatever is still waiting in the channel.
    fn end(&mut self) {
        self.close();
        if let Some(mut rx) = self.rx.take() {
            rx.close();
            while let Ok(m) = rx.try_recv() {
                let _ = m.ack.send(false);
            }
        }
    }
}

/// Runs the process to completion. `on_start` gets the pid; `on_event` gets every stdout line
/// (truncated to `MAX_EVENT_BYTES + 1`) with its sequence number and parsed form.
pub async fn supervise(
    adapter: &dyn RuntimeAdapter,
    spec: &RunSpec,
    t: Timeouts,
    stop_rx: watch::Receiver<Option<StopReason>>,
    on_start: impl FnOnce(u32) + Send,
    on_event: impl FnMut(u64, &[u8], &StreamEvent) + Send,
) -> anyhow::Result<RunReport> {
    supervise_with_input(adapter, spec, t, stop_rx, Input::None, on_start, on_event).await
}

/// How a run ended: its exit code, or the signal that killed it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// The remote runner ended the run because it was itself stopped. Part of the exit, not a
    /// message of its own: that one could come after the exit, and the run would count as crashed.
    pub runner_stopped: bool,
}

/// A started run as `supervise_process` drives it: a local child, or a run on a remote runner
/// whose pipes and signals travel over the runner protocol.
pub struct Process {
    pub pid: Option<u32>,
    pub stdin: Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
    pub stdout: Box<dyn tokio::io::AsyncRead + Send + Unpin>,
    pub stderr: Box<dyn tokio::io::AsyncRead + Send + Unpin>,
    /// Signals the run's whole process group.
    pub signal: Box<dyn Fn(Signal) + Send + Sync>,
    pub exit: std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<Exit>> + Send>>,
}

/// Starts the run as a local child in its own process group (inside bwrap when the spec has a plan).
pub fn spawn_local(adapter: &dyn RuntimeAdapter, spec: &RunSpec) -> anyhow::Result<Process> {
    let mut cmd = adapter.command(spec);
    if let Some(plan) = &spec.sandbox {
        let std_cmd = cmd.as_std();
        // bwrap looks a bare name up in the PATH it is started with; without one, libc's default.
        let path = spec
            .env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map_or("/usr/bin:/bin", |(_, v)| v);
        let program = crate::run::sandbox::check_program(plan, std_cmd.get_program().as_ref(), path)?;
        let args: Vec<std::ffi::OsString> = std_cmd.get_args().map(|a| a.to_owned()).collect();
        let mut wrapped = tokio::process::Command::new(&plan.bwrap);
        wrapped
            .args(crate::run::sandbox::bwrap_args(plan, &program, &args))
            .current_dir(&plan.workdir);
        cmd = wrapped;
    }
    cmd.env_clear()
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let pid = child
        .id()
        .ok_or_else(|| anyhow::anyhow!("child exited before it could be watched"))?;
    let pgid = pid as i32;
    Ok(Process {
        pid: Some(pid),
        stdin: Box::new(child.stdin.take().expect("piped stdin")),
        stdout: Box::new(child.stdout.take().expect("piped stdout")),
        stderr: Box::new(child.stderr.take().expect("piped stderr")),
        signal: Box::new(move |sig| signal_group(pgid, sig)),
        exit: Box::pin(async move {
            use std::os::unix::process::ExitStatusExt;
            // The future owns the child: dropping it kills the run (`kill_on_drop`).
            let status = child.wait().await?;
            Ok(Exit {
                code: status.code(),
                signal: status.signal(),
                runner_stopped: false,
            })
        }),
    })
}

/// Like `supervise`, with `input` going to stdin after the briefing (live chat, spec §6.8; steered
/// task runs, spec §6.4).
pub async fn supervise_with_input(
    adapter: &dyn RuntimeAdapter,
    spec: &RunSpec,
    t: Timeouts,
    stop_rx: watch::Receiver<Option<StopReason>>,
    input: Input,
    on_start: impl FnOnce(u32) + Send,
    on_event: impl FnMut(u64, &[u8], &StreamEvent) + Send,
) -> anyhow::Result<RunReport> {
    let p = spawn_local(adapter, spec)?;
    supervise_process(p, spec.briefing.clone(), t, stop_rx, input, on_start, on_event, |_| {}).await
}

/// Watches a started run to its end: feeds it the briefing (and chat or steered input), reads its
/// stream, enforces the timeouts and runs the stop sequence through `p.signal`.
#[allow(clippy::too_many_arguments)] // one per hook into the run; a struct would only rename them
pub async fn supervise_process(
    p: Process,
    briefing: Vec<u8>,
    t: Timeouts,
    mut stop_rx: watch::Receiver<Option<StopReason>>,
    input: Input,
    on_start: impl FnOnce(u32) + Send,
    mut on_event: impl FnMut(u64, &[u8], &StreamEvent) + Send,
    on_stop: impl Fn(StopReason) + Send + Sync,
) -> anyhow::Result<RunReport> {
    let Process {
        pid,
        stdin,
        stdout,
        stderr,
        signal,
        exit,
    } = p;
    let signal: std::sync::Arc<dyn Fn(Signal) + Send + Sync> = signal.into();
    let mut exit = exit;
    on_start(pid.unwrap_or(0));

    let mut steering = Steering {
        rx: None,
        writer: None,
        pending: Vec::new(),
        close_at: None,
    };
    let (briefing, forward) = match input {
        Input::None => (briefing, None),
        Input::Chat(rx) => (briefing, Some(rx)),
        Input::Steer(rx) => {
            let (w, r) = tokio::sync::mpsc::channel(64);
            steering.rx = Some(rx);
            steering.writer = Some(w);
            (user_line(&String::from_utf8_lossy(&briefing), None), Some(r))
        }
    };
    let mut stdin = stdin;
    tokio::spawn(async move {
        // A CLI that exits without reading its stdin is reported through its stream, not here.
        if stdin.write_all(&briefing).await.is_err() || stdin.flush().await.is_err() {
            return;
        }
        if let Some(mut input) = forward {
            while let Some(msg) = input.recv().await {
                if stdin.write_all(&msg).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        }
    });
    let mut stderr = stderr;
    let stderr_task = tokio::spawn(async move {
        let mut tail = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut chunk).await {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&chunk[..n]);
            if tail.len() > STDERR_TAIL {
                tail.drain(..tail.len() - STDERR_TAIL);
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    });
    let mut stdout = BufReader::new(stdout);

    let mut report = RunReport::default();
    let mut watchdog = Watchdog::new(&t);
    let mut escalation: Option<tokio::task::JoinHandle<()>> = None;
    let mut seq = 0u64;
    let mut buf = Vec::new();
    let mut stdout_open = true;
    let mut stop_open = true;

    let mut progress = crate::stream::Progress::default();
    let mut handle = |line: &[u8], report: &mut RunReport, watchdog: &mut Watchdog, seq: &mut u64| {
        let ev = parse_line(line);
        watchdog.on_line(&ev);
        progress.see(line, &ev);
        report.streamed_tokens = progress.tokens;
        match &ev {
            StreamEvent::Result(r) => report.result = Some(r.clone()),
            StreamEvent::Assistant {
                api_error: Some(err), ..
            } => {
                report.api_error = Some(err.clone());
                if err == "rate_limit" && report.rate_limit.is_none() {
                    report.rate_limit = Some(None);
                }
            }
            StreamEvent::RateLimit {
                limited: true,
                resets_at_ms,
            } => {
                report.rate_limit = Some(resets_at_ms.or(report.rate_limit.flatten()));
            }
            _ => {}
        }
        on_event(*seq, line, &ev);
        *seq += 1;
        ev
    };

    let begin_stop =
        |reason: StopReason, report: &mut RunReport, escalation: &mut Option<tokio::task::JoinHandle<()>>| {
            if report.stop.is_some() {
                return;
            }
            report.stop = Some(reason);
            // Before the first signal, so the run counts as ending wherever that matters.
            on_stop(reason);
            let (g1, g2, sig) = (t.sigint_grace, t.sigterm_grace, signal.clone());
            *escalation = Some(tokio::spawn(async move {
                sig(Signal::SIGINT);
                tokio::time::sleep(g1).await;
                sig(Signal::SIGTERM);
                tokio::time::sleep(g2).await;
                sig(Signal::SIGKILL);
            }));
        };

    let status = loop {
        if report.rate_limit.is_some() {
            begin_stop(StopReason::RateLimited, &mut report, &mut escalation);
        }
        // A stopping run takes nothing more: what it did not confirm goes back to the queue.
        if report.stop.is_some() {
            steering.close();
        }
        let close_at = steering.close_at;
        let deadline = if report.stop.is_none() {
            watchdog.deadline()
        } else {
            None
        };
        tokio::select! {
            read = read_line_capped(&mut stdout, &mut buf, MAX_EVENT_BYTES + 1), if stdout_open => {
                match read {
                    Ok(true) => {
                        let ev = handle(&buf, &mut report, &mut watchdog, &mut seq);
                        steering.see(&ev);
                        buf.clear();
                    }
                    _ => stdout_open = false,
                }
            }
            status = &mut exit => break status?,
            msg = async { match steering.rx.as_mut() { Some(rx) => rx.recv().await, None => std::future::pending().await } } => {
                match msg {
                    Some(m) => steering.send(m, report.stop.is_some()),
                    None => steering.rx = None,
                }
            }
            _ = async { match close_at { Some(at) => tokio::time::sleep_until(at).await, None => std::future::pending().await } } => {
                steering.close();
            }
            _ = async { match deadline { Some((d, _)) => tokio::time::sleep_until(d).await, None => std::future::pending().await } } => {
                if let Some((_, reason)) = deadline {
                    begin_stop(reason, &mut report, &mut escalation);
                }
            }
            changed = stop_rx.changed(), if stop_open => {
                match changed {
                    Ok(()) => {
                        if let Some(reason) = *stop_rx.borrow_and_update() {
                            // A person was asked during this run: that explains the stop, even if
                            // a timeout fired a moment earlier.
                            if reason == StopReason::WaitingHuman && report.stop.is_some() {
                                report.stop = Some(StopReason::WaitingHuman);
                            }
                            begin_stop(reason, &mut report, &mut escalation);
                        }
                    }
                    Err(_) => stop_open = false,
                }
            }
        }
    };

    if let Some(e) = escalation {
        e.abort();
    }
    if status.runner_stopped {
        // A stop that came at the same time may not have been seen yet; it has a reason of its own.
        let pending = *stop_rx.borrow();
        report.stop.get_or_insert(pending.unwrap_or(StopReason::HostLost));
    }
    // Leftovers (backgrounded tools) would otherwise keep the pipe open and keep running.
    signal(Signal::SIGKILL);
    if stdout_open {
        let drain = async {
            while let Ok(true) = read_line_capped(&mut stdout, &mut buf, MAX_EVENT_BYTES + 1).await {
                let ev = handle(&buf, &mut report, &mut watchdog, &mut seq);
                steering.see(&ev);
                buf.clear();
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), drain).await;
    }
    steering.end();
    report.exit_code = status.code;
    report.signal = status.signal;
    // A daemonised tool can hold stderr open forever; do not wait for it, and do not leak the reader.
    let mut stderr_task = stderr_task;
    report.stderr_tail = match tokio::time::timeout(Duration::from_secs(2), &mut stderr_task).await {
        Ok(Ok(tail)) => tail,
        _ => {
            stderr_task.abort();
            String::new()
        }
    };
    Ok(report)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::adapter::claude::ClaudeCli;
    use crate::run::outcome::{Outcome, decide};
    use std::path::PathBuf;

    pub(crate) fn fake_bin() -> PathBuf {
        // Integration tests get CARGO_BIN_EXE_*; unit tests find the sibling binary in target/.
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap().parent().unwrap();
        let bin = dir.join("fake-claude");
        assert!(
            bin.exists(),
            "build fake-claude first: cargo build -p fake-claude ({})",
            bin.display()
        );
        bin
    }

    fn spec(dir: &std::path::Path, scenario: &str) -> RunSpec {
        RunSpec {
            run_id: "r1".into(),
            workdir: dir.to_path_buf(),
            briefing: b"do it".to_vec(),
            model: format!("fake:{scenario}"),
            effort: "medium".into(),
            prompt_file: dir.join("prompt.md"),
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            mcp_config: None,
            settings_file: None,
            sandbox: None,
            skills_dir: None,
            chat: false,
            steer: false,
            resume: None,
            permission_mode: Default::default(),
        }
    }

    fn fast(silence_ms: Option<u64>, max_ms: Option<u64>) -> Timeouts {
        Timeouts {
            silence: silence_ms.map(Duration::from_millis),
            max_run: max_ms.map(Duration::from_millis),
            sigint_grace: Duration::from_millis(300),
            sigterm_grace: Duration::from_millis(300),
        }
    }

    async fn run(scenario: &str, t: Timeouts) -> (RunReport, tempfile::TempDir) {
        run_with_stop(scenario, t, None).await
    }

    async fn run_with_stop(
        scenario: &str,
        t: Timeouts,
        stop_after: Option<Duration>,
    ) -> (RunReport, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let adapter = ClaudeCli { bin: fake_bin() };
        let (tx, rx) = watch::channel(None);
        if let Some(after) = stop_after {
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                let _ = tx.send(Some(StopReason::User));
            });
        } else {
            std::mem::forget(tx);
        }
        let r = supervise(&adapter, &spec(dir.path(), scenario), t, rx, |_| {}, |_, _, _| {})
            .await
            .unwrap();
        (r, dir)
    }

    #[tokio::test]
    async fn success_run_yields_success() {
        let (r, _d) = run("success", fast(None, None)).await;
        assert_eq!(decide(&r), Outcome::Success);
        assert_eq!(r.exit_code, Some(0));
    }

    #[tokio::test]
    async fn exit_143_after_success_result_is_success() {
        let (r, _d) = run("exit143_after_success", fast(None, None)).await;
        assert_eq!(r.exit_code, Some(143));
        assert_eq!(decide(&r), Outcome::Success);
    }

    #[tokio::test]
    async fn silence_timeout_sends_sigint_first() {
        let (r, _d) = run("sigint_graceful", fast(Some(300), None)).await;
        assert_eq!(r.stop, Some(StopReason::Silence));
        assert_eq!(r.result.as_ref().unwrap().subtype, "error_during_execution");
        assert_eq!(r.exit_code, Some(0), "SIGINT alone must have ended the run");
        assert_eq!(decide(&r), Outcome::TimeoutSilence);
    }

    #[tokio::test]
    async fn tool_call_pauses_silence_timer() {
        let (r, _d) = run("tool_call_long", fast(Some(1000), None)).await;
        assert_eq!(r.stop, None);
        assert_eq!(decide(&r), Outcome::Success);
    }

    #[tokio::test]
    async fn max_runtime_stops_chatty_run() {
        let (r, _d) = run("max_runtime", fast(Some(1000), Some(800))).await;
        assert_eq!(decide(&r), Outcome::TimeoutMaxRuntime);
    }

    #[tokio::test]
    async fn ignored_signals_escalate_to_sigkill() {
        let (r, _d) = run("ignores_signals", fast(Some(1000), None)).await; // the fake needs time to install its handlers
        assert_eq!(r.signal, Some(nix::sys::signal::Signal::SIGKILL as i32));
        assert_eq!(decide(&r), Outcome::TimeoutSilence);
    }

    #[tokio::test]
    async fn stop_kills_process_group() {
        let (r, dir) = run_with_stop("spawn_grandchild", fast(None, None), Some(Duration::from_millis(500))).await;
        assert_eq!(decide(&r), Outcome::Stopped);
        let pid: i32 = std::fs::read_to_string(dir.path().join(".fake-claude/grandchild.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Give the kernel a moment to reap; the grandchild is re-parented once its parent dies.
        for _ in 0..50 {
            if nix::sys::signal::kill(Pid::from_raw(pid), None).is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("grandchild {pid} survived the run");
    }

    #[tokio::test]
    async fn crash_without_result_is_crashed() {
        let (r, _d) = run("crash", fast(None, None)).await;
        assert_eq!(decide(&r), Outcome::Crashed);
    }

    #[tokio::test]
    async fn rate_limit_event_stops_run() {
        let (r, _d) = run("rate_limit", fast(None, None)).await;
        assert_eq!(decide(&r), Outcome::RateLimited);
        assert_eq!(r.rate_limit, Some(Some(4_102_444_800_000)));
        let (r, _d) = run("rate_limit_no_reset", fast(None, None)).await;
        assert_eq!(decide(&r), Outcome::RateLimited);
        assert_eq!(r.rate_limit, Some(None));
    }

    #[tokio::test]
    async fn login_text_does_not_flag_auth() {
        let (r, _d) = run("login_text_in_tool_output", fast(None, None)).await;
        assert_eq!(decide(&r), Outcome::Success);
    }

    #[tokio::test]
    async fn auth_error_result_is_auth_failure() {
        let (r, _d) = run("auth_error", fast(None, None)).await;
        assert_eq!(decide(&r), Outcome::AuthFailure);
    }

    #[tokio::test]
    async fn garbage_lines_do_not_break_run() {
        let dir = tempfile::tempdir().unwrap();
        let adapter = ClaudeCli { bin: fake_bin() };
        let (_tx, rx) = watch::channel(None);
        let mut sizes = Vec::new();
        let r = supervise(
            &adapter,
            &spec(dir.path(), "garbage_lines"),
            fast(None, None),
            rx,
            |_| {},
            |_, line, _| sizes.push(line.len()),
        )
        .await
        .unwrap();
        assert_eq!(decide(&r), Outcome::Success);
        assert!(sizes.iter().all(|&s| s <= MAX_EVENT_BYTES + 1));
        assert!(
            sizes.contains(&(MAX_EVENT_BYTES + 1)),
            "the 2 MiB line arrives truncated"
        );
    }

    #[tokio::test]
    async fn result_then_linger_is_stopped_by_silence_and_keeps_success() {
        // The CLI may emit `result` and keep running for background tasks (spike finding 6).
        let (r, _d) = run("result_then_linger", fast(Some(300), None)).await;
        assert_eq!(r.stop, Some(StopReason::Silence));
        assert_eq!(decide(&r), Outcome::Success);
    }

    #[tokio::test]
    async fn briefing_arrives_on_stdin_and_env_is_clean() {
        let (_r, dir) = run("success", fast(None, None)).await;
        let rec_dir = dir.path().join(".fake-claude");
        let rec: serde_json::Value = std::fs::read_dir(&rec_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "json"))
            .map(|p| serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap())
            .unwrap();
        assert_eq!(rec["stdin_bytes"], 5);
        let env = rec["env"].as_object().unwrap();
        assert_eq!(
            env.keys().filter(|k| *k != "__CF_USER_TEXT_ENCODING").count(),
            1,
            "{env:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn timeouts_use_paused_tokio_clock() {
        let t = fast(Some(1000), Some(5000));
        let mut w = Watchdog::new(&t);
        let start = Instant::now();
        assert_eq!(
            w.deadline(),
            Some((start + Duration::from_millis(1000), StopReason::Silence))
        );
        w.on_line(&StreamEvent::Assistant {
            tool_uses: vec!["t".into()],
            api_error: None,
            usage: None,
        });
        assert_eq!(
            w.deadline(),
            Some((start + Duration::from_millis(5000), StopReason::MaxRuntime))
        );
        tokio::time::advance(Duration::from_millis(3000)).await;
        w.on_line(&StreamEvent::User {
            tool_results: vec!["t".into()],
        });
        assert_eq!(
            w.deadline(),
            Some((start + Duration::from_millis(4000), StopReason::Silence))
        );
        let off = Watchdog::new(&Timeouts::from_minutes(0, 0));
        assert_eq!(off.deadline(), None);
    }

    /// A `Process` made of pipes: what a remote run looks like to `supervise_process`.
    struct Scripted {
        stdin: tokio::io::DuplexStream,
        stdout: tokio::io::DuplexStream,
        exit: tokio::sync::oneshot::Sender<Exit>,
        signals: std::sync::Arc<std::sync::Mutex<Vec<Signal>>>,
    }

    fn scripted() -> (Process, Scripted) {
        let (stdin_w, stdin_r) = tokio::io::duplex(1 << 16);
        let (stdout_w, stdout_r) = tokio::io::duplex(1 << 16);
        let (_, stderr_r) = tokio::io::duplex(64);
        let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
        let signals = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = signals.clone();
        let p = Process {
            pid: None,
            stdin: Box::new(stdin_w),
            stdout: Box::new(stdout_r),
            stderr: Box::new(stderr_r),
            signal: Box::new(move |s| seen.lock().unwrap().push(s)),
            exit: Box::pin(async move { exit_rx.await.map_err(std::io::Error::other) }),
        };
        (
            p,
            Scripted {
                stdin: stdin_r,
                stdout: stdout_w,
                exit: exit_tx,
                signals,
            },
        )
    }

    #[tokio::test]
    async fn a_scripted_process_is_supervised_like_a_child() {
        let (p, mut s) = scripted();
        let (_tx, rx) = watch::channel(None);
        let lines = std::sync::Arc::new(std::sync::Mutex::new(0));
        let n = lines.clone();
        let run = tokio::spawn(supervise_process(
            p,
            b"do it".to_vec(),
            fast(None, None),
            rx,
            Input::None,
            |_| {},
            move |_, _, _| *n.lock().unwrap() += 1,
            |_| {},
        ));
        let mut brief = [0u8; 5];
        s.stdin.read_exact(&mut brief).await.unwrap();
        assert_eq!(&brief, b"do it");
        s.stdout
            .write_all(b"{\"type\":\"assistant\",\"message\":{\"content\":[]}}\n{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}\n")
            .await
            .unwrap();
        drop(s.stdout);
        s.exit
            .send(Exit {
                code: Some(0),
                signal: None,
                runner_stopped: false,
            })
            .unwrap();
        let r = run.await.unwrap().unwrap();
        assert!(r.result.is_some(), "{r:?}");
        assert_eq!(r.exit_code, Some(0));
        assert_eq!(*lines.lock().unwrap(), 2);
        assert_eq!(decide(&r), Outcome::Success);
    }

    /// The report of a run whose runner was stopped, after `stream` and, with `user_stop`, a stop
    /// by a person.
    async fn runner_stopped(stream: &str, user_stop: bool) -> RunReport {
        let (p, mut s) = scripted();
        let (tx, rx) = watch::channel(None);
        let run = tokio::spawn(supervise_process(
            p,
            Vec::new(),
            fast(None, None),
            rx,
            Input::None,
            |_| {},
            |_, _, _| {},
            |_| {},
        ));
        s.stdout.write_all(stream.as_bytes()).await.unwrap();
        drop(s.stdout);
        if user_stop {
            tx.send(Some(StopReason::User)).unwrap();
            while s.signals.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        s.exit
            .send(Exit {
                code: None,
                signal: Some(15),
                runner_stopped: true,
            })
            .unwrap();
        run.await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn a_run_its_stopped_runner_ended_is_interrupted_not_crashed() {
        let r = runner_stopped("", false).await;
        assert_eq!(r.stop, Some(StopReason::HostLost));
        assert_eq!(decide(&r), Outcome::Interrupted);
        let done = "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}\n";
        assert_eq!(decide(&runner_stopped(done, false).await), Outcome::Success);
        let r = runner_stopped("", true).await;
        assert_eq!(decide(&r), Outcome::Stopped, "a person stopped it first");
    }

    #[tokio::test]
    async fn a_person_s_stop_counts_even_if_the_exit_is_seen_first() {
        // `select!` may take either when both are there: often enough to see both orders.
        for _ in 0..50 {
            let (p, s) = scripted();
            let (tx, rx) = watch::channel(None);
            tx.send(Some(StopReason::User)).unwrap();
            s.exit
                .send(Exit {
                    code: None,
                    signal: Some(15),
                    runner_stopped: true,
                })
                .unwrap();
            drop(s.stdout);
            let r = supervise_process(
                p,
                Vec::new(),
                fast(None, None),
                rx,
                Input::None,
                |_| {},
                |_, _, _| {},
                |_| {},
            )
            .await;
            assert_eq!(r.unwrap().stop, Some(StopReason::User));
        }
    }

    #[tokio::test]
    async fn a_stop_on_a_scripted_process_escalates_through_its_signal_fn() {
        let (p, s) = scripted();
        let (tx, rx) = watch::channel(None);
        let mut t = fast(None, None);
        t.sigint_grace = Duration::from_millis(50);
        t.sigterm_grace = Duration::from_millis(50);
        let run = tokio::spawn(supervise_process(
            p,
            Vec::new(),
            t,
            rx,
            Input::None,
            |_| {},
            |_, _, _| {},
            |_| {},
        ));
        tx.send(Some(StopReason::User)).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        s.exit
            .send(Exit {
                code: None,
                signal: Some(9),
                runner_stopped: false,
            })
            .unwrap();
        let r = run.await.unwrap().unwrap();
        assert_eq!(r.stop, Some(StopReason::User));
        assert_eq!(r.signal, Some(9));
        let sigs = s.signals.lock().unwrap().clone();
        assert_eq!(
            sigs[..3],
            [Signal::SIGINT, Signal::SIGTERM, Signal::SIGKILL],
            "{sigs:?}"
        );
    }

    /// Reads one stdin line of a scripted run; `None` at EOF.
    async fn stdin_line(r: &mut tokio::io::BufReader<tokio::io::DuplexStream>) -> Option<serde_json::Value> {
        let mut line = String::new();
        let n = r.read_line(&mut line).await.unwrap();
        (n > 0).then(|| serde_json::from_str(&line).unwrap())
    }

    async fn steer(tx: &tokio::sync::mpsc::Sender<Steer>, text: &str) -> tokio::sync::oneshot::Receiver<bool> {
        let (ack, acked) = tokio::sync::oneshot::channel();
        tx.send(Steer { text: text.into(), ack }).await.unwrap();
        acked
    }

    const RESULT: &str = "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}\n";

    #[tokio::test]
    async fn a_steered_message_is_confirmed_by_its_echo_and_stdin_closes_after_the_last_turn() {
        let (p, mut s) = scripted();
        let (_stop, rx) = watch::channel(None);
        let (tx, steer_rx) = tokio::sync::mpsc::channel(4);
        let run = tokio::spawn(supervise_process(
            p,
            b"do it".to_vec(),
            fast(None, None),
            rx,
            Input::Steer(steer_rx),
            |_| {},
            |_, _, _| {},
            |_| {},
        ));
        let mut stdin = tokio::io::BufReader::new(s.stdin);
        let brief = stdin_line(&mut stdin).await.unwrap();
        assert_eq!(brief["type"], "user");
        assert_eq!(
            brief["message"]["content"], "do it",
            "the briefing is the first user message"
        );

        // Echoed during the turn: confirmed, and the turn's end closes stdin.
        let acked = steer(&tx, "also this").await;
        let line = stdin_line(&mut stdin).await.unwrap();
        assert_eq!(line["message"]["content"], "also this");
        let uuid = line["uuid"].as_str().unwrap().to_owned();
        let echo = serde_json::json!({"type": "user", "message": {"role": "user", "content": "also this"}, "uuid": uuid, "isReplay": true});
        s.stdout.write_all(format!("{echo}\n").as_bytes()).await.unwrap();
        assert!(acked.await.unwrap());
        s.stdout.write_all(RESULT.as_bytes()).await.unwrap();
        assert!(stdin_line(&mut stdin).await.is_none(), "stdin closes after the turn");

        // Once stdin is closed, nothing more goes in.
        assert!(!steer(&tx, "too late").await.await.unwrap());
        drop(s.stdout);
        s.exit.send(Exit::default()).unwrap();
        assert_eq!(decide(&run.await.unwrap().unwrap()), Outcome::Success);
    }

    #[tokio::test]
    async fn a_message_echoed_after_the_turn_keeps_stdin_open_for_its_own_turn() {
        let (p, mut s) = scripted();
        let (_stop, rx) = watch::channel(None);
        let (tx, steer_rx) = tokio::sync::mpsc::channel(4);
        let run = tokio::spawn(supervise_process(
            p,
            b"do it".to_vec(),
            fast(None, None),
            rx,
            Input::Steer(steer_rx),
            |_| {},
            |_, _, _| {},
            |_| {},
        ));
        let mut stdin = tokio::io::BufReader::new(s.stdin);
        stdin_line(&mut stdin).await.unwrap();
        let acked = steer(&tx, "next").await;
        stdin_line(&mut stdin).await.unwrap();
        s.stdout.write_all(RESULT.as_bytes()).await.unwrap();
        // The CLI takes the message up after the turn, echoing its text (without a uuid).
        let echo = serde_json::json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "next"}]}});
        s.stdout.write_all(format!("{echo}\n").as_bytes()).await.unwrap();
        assert!(acked.await.unwrap());
        s.stdout.write_all(RESULT.as_bytes()).await.unwrap();
        assert!(
            stdin_line(&mut stdin).await.is_none(),
            "closed after the message's own turn"
        );
        drop(s.stdout);
        s.exit.send(Exit::default()).unwrap();
        run.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_unconfirmed_message_counts_as_not_delivered_when_the_run_ends() {
        let (p, s) = scripted();
        let (_stop, rx) = watch::channel(None);
        let (tx, steer_rx) = tokio::sync::mpsc::channel(4);
        let run = tokio::spawn(supervise_process(
            p,
            b"do it".to_vec(),
            fast(None, None),
            rx,
            Input::Steer(steer_rx),
            |_| {},
            |_, _, _| {},
            |_| {},
        ));
        let mut stdin = tokio::io::BufReader::new(s.stdin);
        stdin_line(&mut stdin).await.unwrap();
        let acked = steer(&tx, "lost").await;
        stdin_line(&mut stdin).await.unwrap();
        drop(s.stdout);
        s.exit.send(Exit::default()).unwrap();
        assert!(!acked.await.unwrap());
        run.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_stopping_run_takes_no_message() {
        let (p, s) = scripted();
        let (stop, rx) = watch::channel(None);
        let (tx, steer_rx) = tokio::sync::mpsc::channel(4);
        let run = tokio::spawn(supervise_process(
            p,
            b"do it".to_vec(),
            fast(None, None),
            rx,
            Input::Steer(steer_rx),
            |_| {},
            |_, _, _| {},
            |_| {},
        ));
        let mut stdin = tokio::io::BufReader::new(s.stdin);
        stdin_line(&mut stdin).await.unwrap();
        stop.send(Some(StopReason::User)).unwrap();
        while s.signals.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!steer(&tx, "now").await.await.unwrap());
        assert!(
            stdin_line(&mut stdin).await.is_none(),
            "a stopping run's stdin is closed"
        );
        drop(s.stdout);
        s.exit.send(Exit::default()).unwrap();
        run.await.unwrap().unwrap();
    }
}
