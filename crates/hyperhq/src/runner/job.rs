//! One run on the runner: its files, the CLI, the stream back, the uploads and the exit report.

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use base64ct::{Base64, Encoding};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use super::Runner;
use crate::worker::place::{RUNNER_EXE, SERVER_PLACEHOLDER};

/// Upload parts stay well below the front's 16 MiB body limit.
const PART: usize = 8 << 20;
const STDERR_TAIL: usize = 16 * 1024;

fn private_dir(p: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)
}

fn write_private(p: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(p)?
        .write_all(data)
}

/// A relative path from the job: plain names only.
fn rel(p: &str) -> anyhow::Result<PathBuf> {
    crate::worker::remote::safe_rel(p).with_context(|| format!("a bad path in the job: {p:?}"))
}

/// The run's private folder, as the server prepared it; `@SERVER@` and the runner's own binary are
/// put into `mcp.json`.
fn write_private_dir(r: &Runner, dir: &Path, job: &Value) -> anyhow::Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    private_dir(dir)?;
    for d in job["dirs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        private_dir(&dir.join(rel(d)?))?;
    }
    for (name, b64) in job["files"].as_object().into_iter().flatten() {
        let mut data = Base64::decode_vec(b64.as_str().unwrap_or("")).map_err(|e| anyhow::anyhow!("{e}"))?;
        if name == "mcp.json" {
            let text = String::from_utf8(data)?
                .replace(SERVER_PLACEHOLDER, &r.server)
                .replace(RUNNER_EXE, &r.exe.display().to_string());
            data = text.into_bytes();
        }
        let path = dir.join(rel(name)?);
        if let Some(parent) = path.parent() {
            private_dir(parent)?;
        }
        write_private(&path, &data)?;
    }
    Ok(())
}

/// Clones the task's repository into `workdir` (once) on the branch `task/<id>`.
async fn clone(repo: &Value, workdir: &Path, private: &Path) -> anyhow::Result<()> {
    let (Some(url), Some(branch)) = (repo["url"].as_str(), repo["branch"].as_str()) else {
        return Ok(());
    };
    if workdir.join(".git").is_dir() {
        return Ok(());
    }
    let mut auth = Vec::new();
    // The run's own GITHUB_TOKEN secret opens GitHub over https; other URLs need what this user has.
    if url.starts_with("https://github.com/")
        && let Ok(token) = std::fs::read_to_string(private.join("secrets/GITHUB_TOKEN"))
    {
        let basic = Base64::encode_string(format!("x-access-token:{}", token.trim()).as_bytes());
        auth = vec![
            "-c".to_owned(),
            format!("http.extraHeader=Authorization: Basic {basic}"),
        ];
    }
    let git = |args: Vec<String>, cwd: Option<&Path>| {
        let mut c = tokio::process::Command::new("git");
        c.args(&auth).args(args).env("GIT_TERMINAL_PROMPT", "0");
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        c
    };
    let out = git(vec!["clone".into(), url.into(), workdir.display().to_string()], None)
        .output()
        .await?;
    anyhow::ensure!(
        out.status.success(),
        "git clone failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let remote = format!("origin/{branch}");
    let has = git(
        vec!["rev-parse".into(), "--verify".into(), "-q".into(), remote.clone()],
        Some(workdir),
    )
    .output()
    .await?
    .status
    .success();
    let mut args = vec!["checkout".to_owned(), "-B".to_owned(), branch.to_owned()];
    if has {
        args.push(remote);
    }
    let out = git(args, Some(workdir)).output().await?;
    anyhow::ensure!(
        out.status.success(),
        "git checkout failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

/// Sends every file below `dir` as `kind` (`results` or `memory`), in parts.
async fn upload(r: &Runner, run: &str, kind: &str, dir: &Path) -> anyhow::Result<()> {
    // shortcut: every file goes up after every run; send only changed files if that gets slow.
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        let Ok(mut rd) = tokio::fs::read_dir(&d).await else {
            continue;
        };
        while let Some(e) = rd.next_entry().await? {
            let t = e.file_type().await?;
            if t.is_dir() {
                if e.file_name() != ".claude" {
                    todo.push(e.path());
                }
                continue;
            }
            if !t.is_file() {
                continue;
            }
            let path = e.path();
            let rel = path.strip_prefix(dir)?.to_string_lossy().into_owned();
            let data = tokio::fs::read(&path).await?;
            let mut offset = 0;
            loop {
                let part = data[offset..].iter().take(PART).copied().collect::<Vec<u8>>();
                let url = format!(
                    "{}/api/company/runner/runs/{run}/files/{kind}/{}?offset={offset}",
                    r.server,
                    rel.split('/').map(percent).collect::<Vec<_>>().join("/")
                );
                let resp = r.http.put(url).bearer_auth(&r.token).body(part.clone()).send().await?;
                anyhow::ensure!(resp.status().is_success(), "upload of {rel}: {}", resp.status());
                offset += part.len();
                if offset >= data.len() {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Percent-encodes a path segment (anything but unreserved characters).
fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Results and memory, then the exit report; retried until the server takes them (it may be out of
/// reach), and no new work meanwhile.
async fn report(r: &Runner, run: &str, job: &Value, exit: &Value) {
    let mut counted = false;
    loop {
        let sent = async {
            if let Some(dir) = job["task"]["dir"].as_str() {
                upload(r, run, "results", &Path::new(dir).join("results")).await?;
            }
            if let Some(dir) = job["memory"]["dir"].as_str() {
                upload(r, run, "memory", Path::new(dir)).await?;
            }
            let resp = r
                .post(&format!("runs/{run}/exit"), exit, Duration::from_secs(30))
                .await?;
            // 404: the server gave the run up meanwhile (it was requeued); nothing more to say.
            anyhow::ensure!(
                resp.status().is_success() || resp.status() == reqwest::StatusCode::NOT_FOUND,
                "exit report: {}",
                resp.status()
            );
            anyhow::Ok(())
        }
        .await;
        match sent {
            Ok(()) => break,
            Err(e) => {
                if !counted {
                    r.pending.fetch_add(1, Ordering::SeqCst);
                    counted = true;
                }
                tracing::warn!(run = %run, "reporting the run failed, retrying: {e:#}");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
    if counted {
        r.pending.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(super) async fn run(
    r: &Runner,
    id: &str,
    mut input: mpsc::UnboundedReceiver<Option<Vec<u8>>>,
) -> anyhow::Result<()> {
    let resp = r
        .post(&format!("jobs/{id}"), &Value::Null, Duration::from_secs(60))
        .await?;
    anyhow::ensure!(resp.status().is_success(), "fetching the job: {}", resp.status());
    let job: Value = resp.json().await?;
    let private = r.data.join("runs").join(id);
    let prepared = async {
        write_private_dir(r, &private, &job)?;
        if let Some(dir) = job["memory"]["dir"].as_str() {
            let dir = Path::new(dir);
            std::fs::create_dir_all(dir)?;
            for (name, b64) in job["memory"]["files"].as_object().into_iter().flatten() {
                let path = dir.join(rel(name)?);
                if let Some(p) = path.parent() {
                    std::fs::create_dir_all(p)?;
                }
                std::fs::write(
                    &path,
                    Base64::decode_vec(b64.as_str().unwrap_or("")).map_err(|e| anyhow::anyhow!("{e}"))?,
                )?;
            }
        }
        if let Some(dir) = job["task"]["dir"].as_str() {
            std::fs::create_dir_all(Path::new(dir).join("results"))?;
        }
        let workdir = PathBuf::from(job["workdir"].as_str().context("the job has no workdir")?);
        clone(&job["task"]["repo"], &workdir, &private).await?;
        std::fs::create_dir_all(&workdir)?;
        anyhow::Ok(workdir)
    }
    .await;
    let workdir = match prepared {
        Ok(w) => w,
        Err(e) => {
            let exit =
                json!({"code": null, "signal": null, "stderr": format!("the runner could not prepare the run: {e:#}")});
            report(r, id, &job, &exit).await;
            let _ = std::fs::remove_dir_all(&private);
            return Ok(());
        }
    };
    let early = r.lock().get(id).and_then(|l| l.early);
    if let Some(sig) = early {
        let exit = json!({"code": null, "signal": sig as i32, "stderr": "stopped before the CLI started"});
        report(r, id, &job, &exit).await;
        let _ = std::fs::remove_dir_all(&private);
        return Ok(());
    }
    let args: Vec<String> = serde_json::from_value(job["args"].clone()).unwrap_or_default();
    let mut cmd = tokio::process::Command::new(&r.claude);
    cmd.args(&args)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()));
    for kv in job["env"].as_array().into_iter().flatten() {
        if let (Some(k), Some(v)) = (kv[0].as_str(), kv[1].as_str()) {
            cmd.env(k, v);
        }
    }
    cmd.current_dir(&workdir)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let exit = json!({"code": null, "signal": null, "stderr": format!("starting {}: {e}", r.claude.display())});
            report(r, id, &job, &exit).await;
            let _ = std::fs::remove_dir_all(&private);
            return Ok(());
        }
    };
    let pgid = child.id().map(|p| p as i32);
    if let Some(l) = r.lock().get_mut(id) {
        l.pgid = pgid;
    }
    let mut stdin = child.stdin.take().expect("piped stdin");
    tokio::spawn(async move {
        while let Some(Some(bytes)) = input.recv().await {
            if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                break;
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
    // Lines go up in batches: whatever arrived within a second, sent together.
    let mut lines = BufReader::new(child.stdout.take().expect("piped stdout")).lines();
    let mut batch = String::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut open = true;
    let status = loop {
        tokio::select! {
            line = lines.next_line(), if open => match line {
                Ok(Some(l)) => {
                    batch.push_str(&l);
                    batch.push('\n');
                    if batch.len() > 256 * 1024 {
                        send_events(r, id, &mut batch).await;
                    }
                }
                _ => open = false,
            },
            _ = tick.tick() => send_events(r, id, &mut batch).await,
            status = child.wait() => break status?,
        }
    };
    if let Some(pgid) = pgid {
        // Whatever the CLI left behind in its group goes with it.
        let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
    }
    if open {
        let drain = async {
            while let Ok(Some(l)) = lines.next_line().await {
                batch.push_str(&l);
                batch.push('\n');
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), drain).await;
    }
    send_events(r, id, &mut batch).await;
    let stderr = tokio::time::timeout(Duration::from_secs(2), stderr_task)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    use std::os::unix::process::ExitStatusExt;
    let exit = json!({"code": status.code(), "signal": status.signal(), "stderr": stderr});
    report(r, id, &job, &exit).await;
    let _ = std::fs::remove_dir_all(&private);
    Ok(())
}

async fn send_events(r: &Runner, run: &str, batch: &mut String) {
    if batch.is_empty() {
        return;
    }
    let body = std::mem::take(batch);
    let sent = r
        .http
        .post(r.url(&format!("runs/{run}/events")))
        .bearer_auth(&r.token)
        .body(body)
        .timeout(Duration::from_secs(30))
        .send()
        .await;
    if let Err(e) = sent {
        // shortcut: lines lost while the server is out of reach; the run is stopped then anyway.
        tracing::warn!(run = %run, "sending events failed: {e:#}");
    }
}
