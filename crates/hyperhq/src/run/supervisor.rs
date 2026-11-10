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
    supervise_with_input(adapter, spec, t, stop_rx, None, on_start, on_event).await
}

/// Like `supervise`, but keeps stdin open after the briefing and forwards everything `input`
/// sends (live chat, spec §6.8). Dropping the sender closes stdin, and the CLI finishes.
pub async fn supervise_with_input(
    adapter: &dyn RuntimeAdapter,
    spec: &RunSpec,
    t: Timeouts,
    mut stop_rx: watch::Receiver<Option<StopReason>>,
    input: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
    on_start: impl FnOnce(u32) + Send,
    mut on_event: impl FnMut(u64, &[u8], &StreamEvent) + Send,
) -> anyhow::Result<RunReport> {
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
    on_start(pid);

    let mut stdin = child.stdin.take().expect("piped stdin");
    let briefing = spec.briefing.clone();
    tokio::spawn(async move {
        // A CLI that exits without reading its stdin is reported through its stream, not here.
        if stdin.write_all(&briefing).await.is_err() {
            return;
        }
        if let Some(mut input) = input {
            while let Some(msg) = input.recv().await {
                if stdin.write_all(&msg).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        }
    });
    let mut stderr = child.stderr.take().expect("piped stderr");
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
    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));

    let mut report = RunReport::default();
    let mut watchdog = Watchdog::new(&t);
    let mut escalation: Option<tokio::task::JoinHandle<()>> = None;
    let mut seq = 0u64;
    let mut buf = Vec::new();
    let mut stdout_open = true;
    let mut stop_open = true;

    let mut per_message: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    let mut handle = |line: &[u8], report: &mut RunReport, watchdog: &mut Watchdog, seq: &mut u64| {
        let ev = parse_line(line);
        watchdog.on_line(&ev);
        if let StreamEvent::Assistant {
            usage: Some((id, n)), ..
        } = &ev
        {
            let e = per_message.entry(id.clone()).or_insert(0);
            *e = (*e).max(*n);
            report.streamed_tokens = per_message.values().sum();
        }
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
    };

    let begin_stop =
        |reason: StopReason, report: &mut RunReport, escalation: &mut Option<tokio::task::JoinHandle<()>>| {
            if report.stop.is_some() {
                return;
            }
            report.stop = Some(reason);
            let (g1, g2) = (t.sigint_grace, t.sigterm_grace);
            *escalation = Some(tokio::spawn(async move {
                signal_group(pgid, Signal::SIGINT);
                tokio::time::sleep(g1).await;
                signal_group(pgid, Signal::SIGTERM);
                tokio::time::sleep(g2).await;
                signal_group(pgid, Signal::SIGKILL);
            }));
        };

    let status = loop {
        if report.rate_limit.is_some() {
            begin_stop(StopReason::RateLimited, &mut report, &mut escalation);
        }
        let deadline = if report.stop.is_none() {
            watchdog.deadline()
        } else {
            None
        };
        tokio::select! {
            read = read_line_capped(&mut stdout, &mut buf, MAX_EVENT_BYTES + 1), if stdout_open => {
                match read {
                    Ok(true) => {
                        handle(&buf, &mut report, &mut watchdog, &mut seq);
                        buf.clear();
                    }
                    _ => stdout_open = false,
                }
            }
            status = child.wait() => break status?,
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
    // Leftovers (backgrounded tools) would otherwise keep the pipe open and keep running.
    signal_group(pgid, Signal::SIGKILL);
    if stdout_open {
        let drain = async {
            while let Ok(true) = read_line_capped(&mut stdout, &mut buf, MAX_EVENT_BYTES + 1).await {
                handle(&buf, &mut report, &mut watchdog, &mut seq);
                buf.clear();
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), drain).await;
    }
    use std::os::unix::process::ExitStatusExt;
    report.exit_code = status.code();
    report.signal = status.signal();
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
            resume: None,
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
}
