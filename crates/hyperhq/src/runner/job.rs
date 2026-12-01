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

use super::{Input, Runner};
use crate::worker::place::{RUNNER_EXE, SERVER_PLACEHOLDER};

/// Upload parts stay well below the front's 16 MiB body limit.
const PART: usize = 8 << 20;
const STDERR_TAIL: usize = 16 * 1024;
const CLONE_TIMEOUT: Duration = Duration::from_secs(600);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn private_dir(p: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p)
}

pub(super) fn write_private(p: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(p)?
        .write_all(data)
}

fn decode(v: &Value) -> anyhow::Result<Vec<u8>> {
    Base64::decode_vec(v.as_str().unwrap_or("")).map_err(|e| anyhow::anyhow!("bad base64 in the job: {e}"))
}

/// A relative path from the job: plain names only.
fn rel(p: &str) -> anyhow::Result<PathBuf> {
    crate::worker::remote::safe_rel(p).with_context(|| format!("a bad path in the job: {p:?}"))
}

/// The run's private folder, as the server prepared it; `@SERVER@` and the runner's own binary are
/// put into `mcp.json`.
fn write_private_dir(r: &Runner, dir: &Path, job: &Value) -> anyhow::Result<()> {
    if std::fs::symlink_metadata(dir).is_ok() {
        std::fs::remove_dir_all(dir)?;
    }
    private_dir(dir)?;
    for d in job["dirs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        private_dir(&dir.join(rel(d)?))?;
    }
    for (name, b64) in job["files"].as_object().into_iter().flatten() {
        let mut data = decode(b64)?;
        if name == "mcp.json" {
            // Both are plain paths/URLs without quotes or backslashes (checked when configured).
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

/// The agent's memory from the server. Written only along plain folders: a link an earlier run
/// planted there (to `runner.toml`, say) is skipped, never followed.
pub(super) fn write_memory(dir: &Path, files: &Value) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    for (name, b64) in files.as_object().into_iter().flatten() {
        let data = decode(b64)?;
        if crate::worker::remote::write_part(dir, &rel(name)?, 0, &data)?.is_err() {
            tracing::warn!(file = %name, "memory file skipped: a link or a file is in the way");
        }
    }
    Ok(())
}

/// The git for the clone, which runs outside the sandbox with the run's GitHub token. Never
/// through PATH: Homebrew is read-only for runs, but not for a process a run starts through
/// LaunchServices (the spec's known limit), and runs can write `~/.cargo/bin`. On macOS also never
/// `/usr/bin/git`: that shim asks `xcrun`, whose cache lies in the temp folder runs can write.
fn git_path() -> anyhow::Result<PathBuf> {
    if cfg!(target_os = "macos") {
        // The link, the command line tools and the image's Xcode belong to root. Admins can write
        // `/Applications`, though: a process outside the sandbox may be able to swap Xcode there.
        developer_git(
            Path::new("/var/db/xcode_select_link"),
            Path::new("/Library/Developer/CommandLineTools"),
        )
    } else {
        Ok("/usr/bin/git".into())
    }
}

/// git in the developer folder `link` points at, else in the command line tools.
fn developer_git(link: &Path, tools: &Path) -> anyhow::Result<PathBuf> {
    std::fs::read_link(link)
        .ok()
        .into_iter()
        .chain([tools.to_owned()])
        .map(|dir| dir.join("usr/bin/git"))
        .find(|git| git.is_file())
        .context("no git in Xcode or the command line tools: install Xcode or select it with xcode-select")
}

/// The task (or chat) folder and the workdir must be what they claim: real folders below
/// `tasks/` or `chats/`, no link anywhere on the way. A run can replace `repo` with a link (to
/// `~/Library/LaunchAgents`, say), and the runner works there outside the sandbox.
pub(super) fn check_task_paths(data: &Path, task_dir: &Path, workdir: &Path) -> anyhow::Result<()> {
    let root = [data.join("tasks"), data.join("chats")]
        .into_iter()
        .find(|r| task_dir.starts_with(r))
        .with_context(|| format!("{} is not below tasks/ or chats/", task_dir.display()))?;
    anyhow::ensure!(
        workdir.starts_with(task_dir),
        "the workdir {} is outside its task folder",
        workdir.display()
    );
    let mut at = root;
    for c in workdir.strip_prefix(&at)?.components() {
        at.push(c);
        match std::fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => anyhow::bail!("{} is a link: refused", at.display()),
            Ok(m) if !m.is_dir() => anyhow::bail!("{} is not a folder", at.display()),
            Ok(_) => {}
            // Not made yet: the runner makes it, as a plain folder.
            Err(_) => break,
        }
    }
    Ok(())
}

/// The CLI to run: the one runner.toml names, else the pinned version from the root-owned
/// install. Never a PATH lookup, for the same reason as `git_path`: a `claude` planted there would
/// get later runs' credentials.
pub(super) fn program(fixed: Option<&PathBuf>, version: Option<&str>) -> anyhow::Result<PathBuf> {
    if let Some(p) = fixed {
        return Ok(p.clone());
    }
    let v = version.context("the server pins no CLI version and runner.toml names no claude")?;
    anyhow::ensure!(crate::cli::valid_version(v), "not a CLI version: {v:?}");
    Ok(Path::new(super::CLI_ROOT).join(v).join("bin/claude"))
}

/// Clones the task's repository into `workdir` (once) on the branch `task/<id>`. Built in
/// `clones/<run>`, where no run can reach (git would run a hook planted meanwhile, outside the
/// sandbox and with the token), and moved in whole, so a half-made clone never counts as ready.
async fn clone(data: &Path, run: &str, repo: &Value, workdir: &Path, private: &Path) -> anyhow::Result<()> {
    let (Some(url), Some(branch)) = (repo["url"].as_str(), repo["branch"].as_str()) else {
        return Ok(());
    };
    if workdir.join(".git").is_dir() {
        return Ok(());
    }
    // The run's own GITHUB_TOKEN secret opens GitHub over https; other URLs need what this user
    // has. Through git's environment config, not argv, so `ps` does not show it.
    let mut auth: Vec<(String, String)> = Vec::new();
    if url.starts_with("https://github.com/")
        && let Ok(token) = std::fs::read_to_string(private.join("secrets/GITHUB_TOKEN"))
    {
        let basic = Base64::encode_string(format!("x-access-token:{}", token.trim()).as_bytes());
        auth = vec![
            ("GIT_CONFIG_COUNT".into(), "1".into()),
            ("GIT_CONFIG_KEY_0".into(), "http.extraHeader".into()),
            ("GIT_CONFIG_VALUE_0".into(), format!("Authorization: Basic {basic}")),
        ];
    }
    let program = git_path()?;
    let git = |args: &[&str], cwd: Option<&Path>| {
        let mut c = tokio::process::Command::new(&program);
        c.args(args)
            .envs(auth.iter().map(|(k, v)| (k, v)))
            .env("GIT_TERMINAL_PROMPT", "0");
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        c.kill_on_drop(true);
        c
    };
    // As on the server: leftovers without a `.git` make way. `check_task_paths` ran just before.
    if std::fs::symlink_metadata(workdir).is_ok() {
        std::fs::remove_dir_all(workdir)?;
    }
    let clones = data.join("clones");
    private_dir(&clones)?;
    let tmp = clones.join(run);
    let _ = std::fs::remove_dir_all(&tmp);
    let tmp_arg = tmp.display().to_string();
    let fresh = async {
        let out = git(&["clone", "--", url, &tmp_arg], None).output().await?;
        anyhow::ensure!(
            out.status.success(),
            "git clone failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        let remote = format!("origin/{branch}");
        let has = git(&["rev-parse", "--verify", "-q", &remote], Some(&tmp))
            .output()
            .await?
            .status
            .success();
        let mut args = vec!["checkout", "-B", branch];
        if has {
            args.push(&remote);
        }
        let out = git(&args, Some(&tmp)).output().await?;
        anyhow::ensure!(
            out.status.success(),
            "git checkout failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        anyhow::Ok(())
    };
    let done = tokio::time::timeout(CLONE_TIMEOUT, fresh)
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("git clone took longer than {CLONE_TIMEOUT:?}")));
    let done = done.and_then(|()| move_into(&tmp, workdir).context("moving the clone into the task folder"));
    if done.is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    done
}

/// Moves a finished clone to `workdir`. The clone took a while, so the task folder is opened
/// without following a link put there since the check; the rename itself follows none.
fn move_into(src: &Path, workdir: &Path) -> anyhow::Result<()> {
    use nix::fcntl::{AT_FDCWD, OFlag, open, renameat};
    let (Some(parent), Some(name)) = (workdir.parent(), workdir.file_name()) else {
        anyhow::bail!("{} has no parent folder", workdir.display());
    };
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let dir = open(parent, flags, nix::sys::stat::Mode::empty())?;
    renameat(AT_FDCWD, src, &dir, name)?;
    Ok(())
}

/// The regular files below `dir` to send, by relative path. Links are never followed (an agent
/// could point one at the runner's token), and `.claude` is never sent.
pub(super) fn files_to_upload(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return out;
    }
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            if e.file_name() == ".claude" {
                continue;
            }
            let Ok(t) = e.file_type() else { continue };
            let path = e.path();
            if t.is_dir() {
                todo.push(path);
            } else if t.is_file()
                && let Ok(rel) = path.strip_prefix(dir)
            {
                out.push((rel.to_string_lossy().into_owned(), path));
            }
        }
    }
    out
}

/// Sends every file below `dir` as `kind` (`results` or `memory`), in parts. A file the server
/// refuses (4xx: a name it does not take, a link in the way there) is skipped; only an unreachable
/// or failing server is an error worth retrying.
async fn upload(r: &Runner, run: &str, kind: &str, dir: &Path) -> anyhow::Result<()> {
    // shortcut: every file goes up after every run; send only changed files if that gets slow.
    let dir = dir.to_owned();
    let files = tokio::task::spawn_blocking(move || files_to_upload(&dir)).await?;
    'files: for (rel, path) in files {
        let data = tokio::fs::read(&path).await?;
        let mut offset = 0;
        loop {
            let end = (offset + PART).min(data.len());
            let url = format!(
                "{}/api/company/runner/runs/{run}/files/{kind}/{}?offset={offset}",
                r.server,
                rel.split('/').map(percent).collect::<Vec<_>>().join("/")
            );
            let resp = r
                .http
                .put(url)
                .bearer_auth(&r.token)
                .body(data[offset..end].to_vec())
                .timeout(UPLOAD_TIMEOUT)
                .send()
                .await?;
            if resp.status().is_client_error() {
                tracing::warn!(run = %run, file = %rel, status = %resp.status(), "the server refused a file; skipped");
                continue 'files;
            }
            anyhow::ensure!(resp.status().is_success(), "upload of {rel}: {}", resp.status());
            offset = end;
            if offset >= data.len() {
                break;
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

/// Results and memory, then the cleanup (the server may send the next run after the exit report)
/// and the exit report; retried until the server takes them (it may be out of
/// reach), and no new work meanwhile. Until it has the report, the server can still hand out a
/// command the run asked for. So no new work starts between the cleanup and a second look.
pub(super) async fn report(r: &Runner, run: &str, job: &Value, exit: &Value) {
    let mut counted = false;
    loop {
        let sent = async {
            if let Some(dir) = job["task"]["dir"].as_str() {
                upload(r, run, "results", &Path::new(dir).join("results")).await?;
            }
            if let Some(dir) = job["memory"]["dir"].as_str() {
                upload(r, run, "memory", Path::new(dir)).await?;
            }
            if !counted {
                r.pending.fetch_add(1, Ordering::SeqCst);
                counted = true;
            }
            r.clean_up().await;
            let resp = r
                .post(&format!("runs/{run}/exit"), exit, Duration::from_secs(30))
                .await?;
            // 4xx: the server gave the run up meanwhile (it was requeued); nothing more to say.
            anyhow::ensure!(
                resp.status().is_success() || resp.status().is_client_error(),
                "exit report: {}",
                resp.status()
            );
            r.clean_up().await;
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

/// Removes the run's private folder (token, secrets, credential), then reports.
async fn finish(r: &Runner, run: &str, job: &Value, private: &Path, exit: Value) {
    let _ = std::fs::remove_dir_all(private);
    report(r, run, job, &exit).await;
}

/// Fetches and runs job `id`. `Err` only when the fetch failed: the job is offered again, and its
/// input goes back to wait for it.
pub(super) async fn run(r: &Runner, id: &str, mut input: Input) -> Result<(), (anyhow::Error, Input)> {
    let fetched = async {
        let resp = r
            .post(&format!("jobs/{id}"), &Value::Null, Duration::from_secs(60))
            .await?;
        anyhow::ensure!(resp.status().is_success(), "fetching the job: {}", resp.status());
        anyhow::Ok(resp.json::<Value>().await?)
    }
    .await;
    let job = match fetched {
        Ok(j) => j,
        Err(e) => return Err((e, input)),
    };
    let private = r.data.join("runs").join(id);
    let prepared = async {
        write_private_dir(r, &private, &job)?;
        if let Some(dir) = job["memory"]["dir"].as_str() {
            write_memory(Path::new(dir), &job["memory"]["files"])?;
        }
        if let Some(dir) = job["task"]["dir"].as_str() {
            std::fs::create_dir_all(Path::new(dir).join("results"))?;
        }
        let workdir = PathBuf::from(job["workdir"].as_str().context("the job has no workdir")?);
        let task_dir = job["task"]["dir"]
            .as_str()
            .map_or_else(|| workdir.clone(), PathBuf::from);
        check_task_paths(&r.data, &task_dir, &workdir)?;
        clone(&r.data, id, &job["task"]["repo"], &workdir, &private).await?;
        std::fs::create_dir_all(&workdir)?;
        anyhow::Ok(workdir)
    }
    .await;
    let workdir = match prepared {
        Ok(w) => w,
        Err(e) => {
            let stderr = format!("the runner could not prepare the run: {e:#}");
            finish(
                r,
                id,
                &job,
                &private,
                json!({"code": null, "signal": null, "stderr": stderr}),
            )
            .await;
            return Ok(());
        }
    };
    let early = r.lock().get(id).and_then(|l| l.early);
    if let Some(sig) = early {
        let exit = json!({
            "code": null,
            "signal": sig as i32,
            "stderr": "stopped before the CLI started",
            "runner_stopped": r.is_stopping(),
        });
        finish(r, id, &job, &private, exit).await;
        return Ok(());
    }
    let args: Vec<String> = serde_json::from_value(job["args"].clone()).unwrap_or_default();
    let program = match program(r.cli_fixed.then_some(&r.claude), job["cli_version"].as_str()) {
        Ok(p) => p,
        Err(e) => {
            let stderr = format!("{e:#}");
            finish(
                r,
                id,
                &job,
                &private,
                json!({"code": null, "signal": null, "stderr": stderr}),
            )
            .await;
            return Ok(());
        }
    };
    // `.claude` where the agent writes starts empty: no run loads settings another planted there.
    let mut masks = vec![workdir.join(".claude")];
    if let Some(dir) = job["task"]["dir"].as_str() {
        masks.push(Path::new(dir).join(".claude"));
    }
    for m in &masks {
        let _ = std::fs::remove_dir_all(m).or_else(|_| std::fs::remove_file(m));
        let _ = std::fs::create_dir_all(m);
    }
    let mut cmd = match &r.sandbox {
        Some((tmp, cache)) => {
            let profile = private.join("profile.sb");
            if !profile.is_file() {
                let stderr = "the job came without its Seatbelt profile";
                finish(
                    r,
                    id,
                    &job,
                    &private,
                    json!({"code": null, "signal": null, "stderr": stderr}),
                )
                .await;
                return Ok(());
            }
            let mut c = tokio::process::Command::new(super::SANDBOX_EXEC);
            c.arg("-f").arg(&profile);
            c.arg("-D").arg(format!("TMP={}", tmp.display()));
            c.arg("-D").arg(format!("CACHE={}", cache.display()));
            c.arg(&program);
            c
        }
        None if !r.no_sandbox => {
            let stderr = format!("this runner's sandbox does not work: {}", r.sandbox_detail);
            finish(
                r,
                id,
                &job,
                &private,
                json!({"code": null, "signal": null, "stderr": stderr}),
            )
            .await;
            return Ok(());
        }
        None => tokio::process::Command::new(&program),
    };
    cmd.args(&args).env_clear().env("PATH", &r.run_path);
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
    // From here until the CLI ended, no cleanup starts; one that works now is waited for.
    let active = r.active.read().await;
    if let Some(cleanup) = &r.cleanup
        && let Err(e) = cleanup.note(id).await
    {
        drop(active);
        // What it leaves behind could not be told from what was there.
        let stderr = format!("the runner could not note the running processes: {e:#}");
        let exit = json!({"code": null, "signal": null, "stderr": stderr});
        finish(r, id, &job, &private, exit).await;
        return Ok(());
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            if let Some(cleanup) = &r.cleanup {
                cleanup.forget(id);
            }
            drop(active);
            let stderr = format!("starting {}: {e}", program.display());
            finish(
                r,
                id,
                &job,
                &private,
                json!({"code": null, "signal": null, "stderr": stderr}),
            )
            .await;
            return Ok(());
        }
    };
    let pgid = child.id().map(|p| p as i32);
    let missed = r.lock().get_mut(id).and_then(|l| {
        l.pgid = pgid;
        l.early.take()
    });
    if let (Some(pgid), Some(sig)) = (pgid, missed) {
        // It came after the check above, while the CLI was starting.
        let _ = killpg(Pid::from_raw(pgid), sig);
    }
    if let Some(pgid) = pgid
        && let Err(e) = super::record_group(&r.data, id, pgid)
    {
        // Without the note this CLI could outlive a killed runner; the run itself is fine.
        tracing::warn!(run = %id, "noting the CLI's process group failed: {e:#}");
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
    // Lines go up in batches: whatever arrived within a second, sent together. Bytes, not text: a
    // line that is not UTF-8 must not stop the reading (the CLI would block on a full pipe).
    let mut out = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut line = Vec::new();
    let mut batch = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut open = true;
    let status = loop {
        tokio::select! {
            read = out.read_until(b'\n', &mut line), if open => match read {
                Ok(n) if n > 0 => {
                    batch.append(&mut line);
                    if !batch.ends_with(b"\n") {
                        batch.push(b'\n');
                    }
                    if batch.len() > 256 * 1024 {
                        send_events(r, id, &mut batch).await;
                    }
                }
                _ => open = false,
            },
            _ = tick.tick() => send_events(r, id, &mut batch).await,
            status = child.wait() => break status,
        }
    };
    // Now, not later: a stop during the uploads does not explain how this run ended.
    let runner_stopped = r.is_stopping();
    if let Some(l) = r.lock().get_mut(id) {
        // Reaped: the group id may belong to someone else soon.
        l.pgid = None;
        l.early = None;
    }
    if let Some(pgid) = pgid {
        // Whatever the CLI left behind in its group goes with it.
        let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
    }
    super::forget_group(&r.data, id);
    drop(active);
    if open {
        let drain = async {
            while let Ok(n) = out.read_until(b'\n', &mut line).await {
                if n == 0 {
                    break;
                }
                batch.append(&mut line);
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
    let exit = match status {
        Ok(s) => json!({
            "code": s.code(),
            "signal": s.signal(),
            "stderr": stderr,
            "runner_stopped": runner_stopped,
        }),
        Err(e) => json!({"code": null, "signal": null, "stderr": format!("waiting for the CLI: {e}")}),
    };
    finish(r, id, &job, &private, exit).await;
    Ok(())
}

async fn send_events(r: &Runner, run: &str, batch: &mut Vec<u8>) {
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
    match sent {
        Ok(resp) if resp.status().is_success() => {}
        // shortcut: lines lost while the server is out of reach; the run is stopped then anyway.
        Ok(resp) => tracing::warn!(run = %run, status = %resp.status(), "events refused"),
        Err(e) => tracing::warn!(run = %run, "sending events failed: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uploads_never_follow_links_and_skip_claude() {
        let d = tempfile::tempdir().unwrap();
        let results = d.path().join("results");
        std::fs::create_dir_all(results.join("sub")).unwrap();
        std::fs::write(results.join("a.txt"), "a").unwrap();
        std::fs::write(results.join("sub/b.txt"), "b").unwrap();
        std::fs::write(results.join(".claude"), "planted").unwrap();
        std::fs::create_dir_all(results.join("x/.claude")).unwrap();
        std::fs::write(results.join("x/.claude/settings.json"), "{}").unwrap();
        let secret = d.path().join("token");
        std::fs::write(&secret, "ghq_rk_x").unwrap();
        std::os::unix::fs::symlink(&secret, results.join("leak")).unwrap();
        std::os::unix::fs::symlink(d.path(), results.join("up")).unwrap();
        let mut got: Vec<String> = files_to_upload(&results).into_iter().map(|(r, _)| r).collect();
        got.sort();
        assert_eq!(got, ["a.txt", "sub/b.txt"]);
        let linked = d.path().join("linked");
        std::os::unix::fs::symlink(&results, &linked).unwrap();
        assert!(
            files_to_upload(&linked).is_empty(),
            "a results folder that is a link sends nothing"
        );
    }

    #[test]
    fn memory_files_never_write_through_a_link() {
        let d = tempfile::tempdir().unwrap();
        let memory = d.path().join("memory/a1");
        std::fs::create_dir_all(&memory).unwrap();
        let target = d.path().join("runner.toml");
        std::fs::write(&target, "server = 1").unwrap();
        std::os::unix::fs::symlink(&target, memory.join("MEMORY.md")).unwrap();
        let files =
            json!({"MEMORY.md": Base64::encode_string(b"server = 2"), "notes/n.md": Base64::encode_string(b"n")});
        write_memory(&memory, &files).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "server = 1");
        assert_eq!(std::fs::read_to_string(memory.join("notes/n.md")).unwrap(), "n");
    }

    #[test]
    fn a_task_folder_or_repo_that_is_a_link_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("hyperhq");
        let task = data.join("tasks/t1");
        std::fs::create_dir_all(&task).unwrap();
        assert!(
            check_task_paths(&data, &task, &task.join("repo")).is_ok(),
            "not there yet is fine"
        );
        std::fs::create_dir_all(task.join("repo")).unwrap();
        assert!(check_task_paths(&data, &task, &task.join("repo")).is_ok());
        std::fs::remove_dir(task.join("repo")).unwrap();
        let agents = d.path().join("Library/LaunchAgents");
        std::fs::create_dir_all(&agents).unwrap();
        std::os::unix::fs::symlink(&agents, task.join("repo")).unwrap();
        let e = check_task_paths(&data, &task, &task.join("repo")).unwrap_err();
        assert!(e.to_string().contains("link"), "{e}");
        let other = data.join("tasks/t2");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::remove_file(task.join("repo")).unwrap();
        std::fs::remove_dir(&task).unwrap();
        std::os::unix::fs::symlink(&other, &task).unwrap();
        assert!(check_task_paths(&data, &task, &task).is_err(), "the task folder itself");
        let elsewhere = d.path().join("elsewhere");
        assert!(
            check_task_paths(&data, &elsewhere, &elsewhere).is_err(),
            "outside tasks/ and chats/"
        );
    }

    #[test]
    fn the_cli_is_the_pinned_one_or_the_fixed_one_never_a_lookup() {
        let pinned = program(None, Some("2.1.312")).unwrap();
        assert_eq!(pinned, Path::new(super::super::CLI_ROOT).join("2.1.312/bin/claude"));
        assert!(
            program(None, None).is_err(),
            "nothing pinned and nothing fixed: no PATH lookup"
        );
        for bad in ["../../bin", "/usr/bin", "2.1.312/../x", ""] {
            assert!(program(None, Some(bad)).is_err(), "{bad:?}");
        }
        let fixed = PathBuf::from("/opt/fake/claude");
        assert_eq!(program(Some(&fixed), Some("2.1.312")).unwrap(), fixed);
    }

    #[test]
    fn git_is_never_the_xcrun_shim() {
        let d = tempfile::tempdir().unwrap();
        let dev = d.path().join("Xcode.app/Contents/Developer");
        let tools = d.path().join("CommandLineTools");
        let link = d.path().join("xcode_select_link");
        for dir in [&dev, &tools] {
            std::fs::create_dir_all(dir.join("usr/bin")).unwrap();
        }
        assert!(
            developer_git(&link, &tools).is_err(),
            "no git anywhere: no fallback to a shim"
        );
        std::fs::write(tools.join("usr/bin/git"), "").unwrap();
        assert_eq!(
            developer_git(&link, &tools).unwrap(),
            tools.join("usr/bin/git"),
            "no link"
        );
        std::os::unix::fs::symlink(&dev, &link).unwrap();
        assert_eq!(
            developer_git(&link, &tools).unwrap(),
            tools.join("usr/bin/git"),
            "the selected developer dir has no git"
        );
        std::fs::write(dev.join("usr/bin/git"), "").unwrap();
        assert_eq!(developer_git(&link, &tools).unwrap(), dev.join("usr/bin/git"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_macs_git_runs_and_is_not_usr_bin_git() {
        let git = git_path().unwrap();
        assert_ne!(git, Path::new("/usr/bin/git"));
        let out = std::process::Command::new(&git).arg("--version").output().unwrap();
        assert!(
            String::from_utf8_lossy(&out.stdout).starts_with("git version"),
            "{}",
            git.display()
        );
    }

    /// A repository with one commit, and the job's description of it.
    fn source_repo(dir: &Path) -> Value {
        let src = dir.join("source");
        std::fs::create_dir_all(&src).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new(git_path().unwrap())
                .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
                .args(args)
                .current_dir(&src)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&["init", "-q"]);
        std::fs::write(src.join("a.txt"), "a").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "one"]);
        json!({"url": src.display().to_string(), "branch": "task/t1"})
    }

    #[tokio::test]
    async fn a_clone_is_made_out_of_reach_and_moved_in_whole() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (data, private) = (d.path().join("hyperhq"), d.path().join("private"));
        let task = data.join("tasks/t1");
        std::fs::create_dir_all(&task).unwrap();
        let repo = source_repo(d.path());
        let work = task.join("repo");
        // Nothing can be created in the task folder now: every git step must work without it, and
        // only the move at the end fails. (root ignores modes, so there is nothing to see then.)
        if !nix::unistd::geteuid().is_root() {
            std::fs::set_permissions(&task, std::fs::Permissions::from_mode(0o555)).unwrap();
            let e = clone(&data, "r1", &repo, &work, &private).await.unwrap_err();
            std::fs::set_permissions(&task, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(format!("{e:#}").contains("moving the clone"), "{e:#}");
            assert!(!work.exists());
        }
        clone(&data, "r1", &repo, &work, &private).await.unwrap();
        assert_eq!(std::fs::read_to_string(work.join("a.txt")).unwrap(), "a");
        assert_eq!(
            std::fs::read_to_string(work.join(".git/HEAD")).unwrap(),
            "ref: refs/heads/task/t1\n"
        );
        assert_eq!(
            std::fs::read_dir(data.join("clones")).unwrap().count(),
            0,
            "nothing left behind"
        );
        // Leftovers without a `.git` make way, as on the server.
        std::fs::remove_dir_all(work.join(".git")).unwrap();
        std::fs::write(work.join("old.txt"), "old").unwrap();
        clone(&data, "r1", &repo, &work, &private).await.unwrap();
        assert!(work.join(".git").is_dir() && !work.join("old.txt").exists());
        // A second run keeps the working copy.
        std::fs::write(work.join("b.txt"), "b").unwrap();
        clone(&data, "r2", &repo, &work, &private).await.unwrap();
        assert!(work.join("b.txt").exists());
    }

    #[test]
    fn a_clone_never_moves_through_a_link() {
        let d = tempfile::tempdir().unwrap();
        let made = |name: &str| {
            let dir = d.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("file"), name).unwrap();
            dir
        };
        let outside = made("outside");
        // The task folder itself is a link.
        let linked = d.path().join("t-link");
        std::os::unix::fs::symlink(&outside, &linked).unwrap();
        assert!(move_into(&made("c1"), &linked.join("repo")).is_err());
        assert!(!outside.join("repo").exists());
        // `repo` is a link: it is replaced, never followed, or the move fails.
        let task = made("t1");
        std::os::unix::fs::symlink(&outside, task.join("repo")).unwrap();
        let _ = move_into(&made("c2"), &task.join("repo"));
        assert_eq!(std::fs::read_to_string(outside.join("file")).unwrap(), "outside");
        // An existing folder with files is never overwritten; the normal case works.
        let full = made("t2");
        std::fs::create_dir(full.join("repo")).unwrap();
        std::fs::write(full.join("repo/keep"), "k").unwrap();
        assert!(move_into(&made("c3"), &full.join("repo")).is_err());
        assert!(full.join("repo/keep").exists());
        let fresh = made("t3");
        move_into(&made("c4"), &fresh.join("repo")).unwrap();
        assert_eq!(std::fs::read_to_string(fresh.join("repo/file")).unwrap(), "c4");
    }
}
