//! `hyperhq runner --root` (mac remote runner design 2026-11-20, slice S5): the root helper in
//! the VM. It polls the server with its own token, runs the commands a person allowed, one at a
//! time, and reports how each ended. It listens on nothing and trusts only its own root-owned
//! files and the server: never `~admin/hyperhq`, which runs can reach through the runner's user.
//!
//! Known limits:
//! - A process that leaves the command's group (a daemon) is not stopped. The cleanup after a run
//!   ends it if it runs as the runner's user; root's stay, a person approved their start.
//! - If the helper is killed or crashes, its command may go on. The agent is told it may have run.
//! - A run can kill commands that run as the runner's user, not root's and not the helper.
//! - A command that runs as root can change the runner, its marker and its token. That is part of
//!   saying yes to it.

use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use nix::fcntl::{OFlag, open, openat};
use nix::sys::signal::{Signal, killpg};
use nix::sys::stat::{FileStat, Mode, SFlag, fstat};
use nix::unistd::{Group, Pid, User, fchdir, geteuid};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

const ROOT_DIR: &str = "/usr/local/hyperhq/root";
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
const LIMIT: Duration = Duration::from_secs(600);
/// Between SIGTERM and SIGKILL.
const GRACE: Duration = Duration::from_secs(10);
/// How long to read on after the command ended: a process that left its group can keep the pipe.
const DRAIN: Duration = Duration::from_secs(2);
/// How long a stopping helper tries to send the last result. With `GRACE` and `DRAIN` it stays
/// below launchd's `ExitTimeOut` (30 s).
const LAST_RESULT: Duration = Duration::from_secs(5);
const OUTPUT_MAX: usize = 32 * 1024;

/// `root.toml`, next to the token.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// The front's base URL.
    server: String,
    /// The runner's user, whom Homebrew runs as.
    user: String,
    /// Plain HTTP lets anyone on the way send commands as root: only for tests.
    #[serde(default)]
    allow_http: bool,
}

/// The runner's user. `ids`: its uid and the gid of the group `admin` (casks write to
/// /Applications); `None` in tests, where nothing changes its user.
struct Account {
    name: String,
    ids: Option<(u32, u32)>,
    home: PathBuf,
}

/// Who a command runs as (`None`: as the helper itself) and its whole environment.
struct Spec {
    ids: Option<(u32, u32)>,
    env: Vec<(&'static str, String)>,
}

/// A command as the server hands it out.
#[derive(Deserialize)]
struct Job {
    id: String,
    run_as: String,
    command: String,
    workdir: PathBuf,
}

fn check_user(euid: u32, unprivileged: bool) -> anyhow::Result<()> {
    match (euid, unprivileged) {
        (0, false) => Ok(()),
        (_, false) => bail!("the root helper must run as root"),
        (0, true) => bail!("--unprivileged is for tests and never runs as root"),
        (_, true) => Ok(()),
    }
}

fn parse_config(text: &str) -> anyhow::Result<Config> {
    let mut cfg: Config = toml::from_str(text)?;
    let url = reqwest::Url::parse(&cfg.server).with_context(|| format!("server {:?}", cfg.server))?;
    ensure!(
        url.scheme() == "https" || (cfg.allow_http && url.scheme() == "http"),
        "server must be an https:// URL"
    );
    cfg.server.truncate(cfg.server.trim_end_matches('/').len());
    Ok(cfg)
}

/// Refuses what belongs to someone else or is open to them.
fn check_private(stat: &FileStat, kind: SFlag, owner: u32) -> anyhow::Result<()> {
    let mode = stat.st_mode;
    ensure!(
        mode & SFlag::S_IFMT.bits() == kind.bits(),
        "it is not of the expected type"
    );
    ensure!(stat.st_uid == owner, "it belongs to uid {}, not {owner}", stat.st_uid);
    ensure!(
        mode & 0o077 == 0,
        "it is open to others (mode {:o}): chmod go= it",
        mode & 0o777
    );
    Ok(())
}

/// Reads `dir/file`. Both are checked after they were opened, so neither can be swapped between.
fn read_private(dir: &Path, file: &str, owner: u32) -> anyhow::Result<String> {
    let read = || {
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        let d = open(dir, flags | OFlag::O_DIRECTORY, Mode::empty())?;
        check_private(&fstat(&d)?, SFlag::S_IFDIR, owner).context("the folder")?;
        // Without O_NONBLOCK, opening a pipe would wait forever.
        let f = openat(&d, file, flags | OFlag::O_NONBLOCK, Mode::empty())?;
        check_private(&fstat(&f)?, SFlag::S_IFREG, owner)?;
        let mut text = String::new();
        std::fs::File::from(f).read_to_string(&mut text)?;
        anyhow::Ok(text)
    };
    read().with_context(|| format!("reading {}", dir.join(file).display()))
}

/// Opens a command's folder, which must be below `<home>/hyperhq/tasks/`. Runs can write there,
/// so every folder on the way is opened from the one before, and none may be a link. `home` is
/// a real path.
fn open_workdir(home: &Path, workdir: &Path) -> anyhow::Result<OwnedFd> {
    let tasks = home.join("hyperhq/tasks");
    let outside = || format!("{} is not a plain folder below {}", workdir.display(), tasks.display());
    // As text: `Path` drops `.` and doubled slashes.
    let below = workdir
        .to_str()
        .zip(tasks.to_str())
        .and_then(|(w, t)| w.strip_prefix(t)?.strip_prefix('/'))
        .with_context(outside)?;
    ensure!(!below.split('/').any(|n| matches!(n, "" | "." | "..")), outside());
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut dir = open("/", flags, Mode::empty())?;
    for part in tasks.components().chain(Path::new(below).components()) {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => {
                dir = openat(&dir, name, flags, Mode::empty())
                    .with_context(|| format!("opening {} of {}", name.display(), workdir.display()))?;
            }
            _ => bail!(outside()),
        }
    }
    Ok(dir)
}

/// How to run a command as `run_as`. Pure, so both cases are tested without root.
fn spec(run_as: &str, user: &Account) -> anyhow::Result<Spec> {
    let (ids, name, home, path) = match run_as {
        "root" => (None, "root", "/var/root".to_owned(), SYSTEM_PATH.to_owned()),
        "admin" => (
            user.ids,
            user.name.as_str(),
            user.home.display().to_string(),
            // Last: the runner's user can write there.
            format!("{SYSTEM_PATH}:/opt/homebrew/bin"),
        ),
        other => bail!("unknown user {other:?}"),
    };
    Ok(Spec {
        ids,
        env: vec![
            ("HOME", home),
            ("USER", name.to_owned()),
            ("LOGNAME", name.to_owned()),
            ("PATH", path),
        ],
    })
}

/// Starts the command in `dir` and returns it with the reading end of its output. The helper
/// itself goes there, because a path would be looked up again and a run could have swapped it.
/// It runs one command at a time and nothing else depends on its folder; no `.await` in between.
fn start(
    command: &str,
    spec: &Spec,
    dir: Option<&OwnedFd>,
) -> anyhow::Result<(tokio::process::Child, tokio::net::unix::pipe::Receiver)> {
    let (reader, writer) = std::io::pipe()?;
    let reader = tokio::net::unix::pipe::Receiver::from_owned_fd(reader.into())?;
    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(command)
        .env_clear()
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .process_group(0);
    if let Some((uid, gid)) = spec.ids {
        cmd.uid(uid).gid(gid);
    }
    let child = match dir {
        None => cmd.spawn(),
        Some(dir) => {
            fchdir(dir)?;
            let child = cmd.spawn();
            if let Err(e) = std::env::set_current_dir("/") {
                tracing::error!("cannot leave the command's folder: {e}");
            }
            child
        }
    }?;
    // `cmd` ends here and with it the last writing ends on this side, so the pipe can end.
    Ok((child, reader))
}

fn report(code: Option<i32>, signal: Option<i32>, note: Option<String>, output: &str) -> Value {
    json!({"exit_code": code, "signal": signal, "note": note, "output": output})
}

/// Runs one command to its end, its time limit or `stop` (which says why), and returns the report.
async fn execute(
    command: &str,
    spec: &Spec,
    dir: Option<&OwnedFd>,
    limit: Duration,
    mut stop: watch::Receiver<Option<&'static str>>,
) -> Value {
    use std::os::unix::process::ExitStatusExt;
    let early = *stop.borrow();
    if let Some(why) = early {
        return report(None, None, Some(format!("not started: {why}")), "");
    }
    let (mut child, mut reader) = match start(command, spec, dir) {
        Ok(started) => started,
        Err(e) => return report(None, None, Some(format!("could not start: {e:#}")), ""),
    };
    // 0 and 1 would signal far more than one group.
    let group = child
        .id()
        .and_then(|p| i32::try_from(p).ok())
        .filter(|p| *p > 1)
        .map(Pid::from_raw);
    let signal = |sig: Option<Signal>| group.is_some_and(|g| killpg(g, sig).is_ok());

    let tail = Arc::new(Mutex::new(Vec::new()));
    let kept = tail.clone();
    let mut reading = tokio::spawn(async move {
        let mut buf = vec![0u8; 1 << 16];
        while let Ok(n @ 1..) = reader.read(&mut buf).await {
            let mut tail = kept.lock().unwrap_or_else(|p| p.into_inner());
            tail.extend_from_slice(&buf[..n]);
            let over = tail.len().saturating_sub(OUTPUT_MAX);
            tail.drain(..over);
        }
    });

    let why = tokio::select! {
        _ = child.wait() => None,
        () = tokio::time::sleep(limit) => Some(format!("stopped after {} s", limit.as_secs())),
        Ok(why) = stop.wait_for(Option::is_some) => why.map(|why| format!("stopped: {why}")),
    };
    if why.is_some() {
        signal(Some(Signal::SIGTERM));
        let deadline = tokio::time::Instant::now() + GRACE;
        // The shell ends at once, what it started may need the time. A group of which only
        // zombies are left cannot be signalled either.
        while tokio::time::Instant::now() < deadline {
            let left = tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
            if left.is_ok() {
                if !signal(None) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    signal(Some(Signal::SIGKILL));
    let status = child.wait().await;
    if tokio::time::timeout(DRAIN, &mut reading).await.is_err() {
        reading.abort();
    }
    let tail = tail.lock().unwrap_or_else(|p| p.into_inner());
    let output = String::from_utf8_lossy(&tail);
    match status {
        Ok(s) => report(s.code(), s.signal(), why, &output),
        Err(e) => report(None, None, Some(format!("its end is not known: {e}")), &output),
    }
}

/// Says why the command must stop; the first reason stays.
fn set(stop: &watch::Sender<Option<&'static str>>, why: &'static str) {
    stop.send_if_modified(|s| s.is_none() && s.replace(why).is_none());
}

struct Helper {
    server: String,
    /// This process and its polls so far, so the server can tell a late one.
    id: String,
    polls: AtomicU64,
    token: String,
    user: Account,
    http: reqwest::Client,
}

impl Helper {
    async fn post(&self, path: &str, body: &Value, timeout: Duration) -> anyhow::Result<reqwest::Response> {
        Ok(self
            .http
            .post(format!("{}/api/company/runner/root/{path}", self.server))
            .bearer_auth(&self.token)
            .json(body)
            .timeout(timeout)
            .send()
            .await?)
    }

    /// One poll. `running` must name the command from the moment it was received until the server
    /// took or refused its result: the server gives up one that is missing from a poll. `Ok(None)`:
    /// the token is not valid any more.
    async fn poll(&self, running: Option<&str>, wait_ms: u64) -> anyhow::Result<Option<Value>> {
        let seq = self.polls.fetch_add(1, Ordering::Relaxed);
        let body = json!({"running": running, "wait_ms": wait_ms, "helper": self.id, "seq": seq});
        let r = self
            .post("poll", &body, Duration::from_millis(wait_ms + 15_000))
            .await?;
        if r.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Ok(None);
        }
        Ok(Some(r.error_for_status()?.json().await?))
    }

    /// Waits for the next command.
    async fn next(&self) -> Job {
        loop {
            let asked = tokio::time::Instant::now();
            match self.poll(None, 25_000).await {
                Ok(Some(answer)) if !answer["command"].is_null() => {
                    match serde_json::from_value(answer["command"].clone()) {
                        Ok(job) => return job,
                        // The next poll does not list it, so the server tells the agent.
                        Err(e) => tracing::error!("cannot read the command: {e}"),
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => tracing::warn!("the token is not valid: pair this runner again"),
                Err(e) => tracing::warn!("poll failed: {e:#}"),
            }
            // Neither an error nor an early answer may turn into a busy loop.
            if asked.elapsed() < Duration::from_secs(1) {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }

    /// Polls for `id` once and sets `stop` if it must not run. False: the server said nothing.
    async fn check(&self, id: &str, wait_ms: u64, stop: &watch::Sender<Option<&'static str>>) -> bool {
        match self.poll(Some(id), wait_ms).await {
            Ok(Some(answer)) if answer["cancel"] == true => set(stop, "its run ended"),
            Ok(Some(_)) => {}
            // Paired again or removed: this command is no longer this helper's to run.
            Ok(None) => set(stop, "the helper's token is not valid any more"),
            Err(e) => {
                tracing::warn!("poll failed: {e:#}");
                return false;
            }
        }
        true
    }

    /// Asks whether `id` may still start, until the server answers or `stop` is set: the answer
    /// that handed it out can be old, for example when the VM slept.
    // shortcut: the run can also end between this answer and the start (the VM may even sleep
    // then), and the command starts for an ended run; the next poll then stops it. The server
    // gives the runner no new run meanwhile, but a job already fetched may start its CLI.
    async fn confirm(&self, id: &str, stop: &watch::Sender<Option<&'static str>>) {
        let mut stopped = stop.subscribe();
        let ask = async {
            while !self.check(id, 0, stop).await {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        tokio::select! {
            () = ask => {}
            _ = stopped.wait_for(Option::is_some) => {}
        }
    }

    /// Keeps listing `id` as running, and stops it when the server says so.
    async fn watch(&self, id: &str, stop: &watch::Sender<Option<&'static str>>) {
        loop {
            let asked = tokio::time::Instant::now();
            self.check(id, 2_000, stop).await;
            if asked.elapsed() < Duration::from_secs(1) {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }

    async fn run(&self, job: &Job, stop: watch::Receiver<Option<&'static str>>) -> Value {
        let prepared =
            spec(&job.run_as, &self.user).and_then(|spec| Ok((spec, open_workdir(&self.user.home, &job.workdir)?)));
        match prepared {
            Ok((spec, dir)) => execute(&job.command, &spec, Some(&dir), LIMIT, stop).await,
            Err(e) => report(None, None, Some(format!("could not start: {e:#}")), ""),
        }
    }

    /// Sends a result until the server takes or refuses it.
    async fn send(&self, id: &str, result: &Value) {
        let path = format!("commands/{id}/result");
        loop {
            match self.post(&path, result, Duration::from_secs(15)).await {
                Ok(r) if r.status().is_success() => return,
                // Too slow or too often: the front's answers, which say nothing about the result.
                Ok(r) if r.status().is_client_error() && !matches!(r.status().as_u16(), 408 | 429) => {
                    tracing::warn!(command = %id, status = %r.status(), "the server refused the result");
                    return;
                }
                Ok(r) => tracing::warn!(command = %id, status = %r.status(), "sending the result failed"),
                Err(e) => tracing::warn!(command = %id, "sending the result failed: {e:#}"),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Runs `job` and reports it. The log gets ids, exit codes and notes, never commands or output.
    async fn handle(&self, job: &Job, stop: &watch::Sender<Option<&'static str>>, stopping: &watch::Sender<bool>) {
        self.confirm(&job.id, stop).await;
        tracing::info!(command = %job.id, run_as = %job.run_as, "confirmed");
        let work = async {
            let result = self.run(job, stop.subscribe()).await;
            tracing::info!(
                command = %job.id,
                exit_code = %result["exit_code"],
                signal = %result["signal"],
                note = %result["note"],
                "ended"
            );
            let mut ending = stopping.subscribe();
            tokio::select! {
                () = self.send(&job.id, &result) => {}
                () = async {
                    let _ = ending.wait_for(|s| *s).await;
                    tokio::time::sleep(LAST_RESULT).await;
                } => tracing::warn!(command = %job.id, "stopping without having sent the result"),
            }
        };
        tokio::select! {
            () = work => {}
            () = self.watch(&job.id, stop) => {}
        }
    }
}

/// The runner's user from the user database, with its real home: never from what the runner says.
fn account(name: &str, unprivileged: Option<&Path>) -> anyhow::Result<Account> {
    let user = User::from_name(name)?.with_context(|| format!("there is no user {name}"))?;
    ensure!(!user.uid.is_root(), "`user` in root.toml must not be root");
    let (home, ids) = match unprivileged {
        Some(home) => (home, None),
        None => {
            let admin = Group::from_name("admin")?.context("there is no group admin")?;
            (user.dir.as_path(), Some((user.uid.as_raw(), admin.gid.as_raw())))
        }
    };
    let home = home
        .canonicalize()
        .with_context(|| format!("the home folder {}", home.display()))?;
    Ok(Account {
        name: user.name,
        ids,
        home,
    })
}

/// Polls for commands and runs them until `shutdown`, which ends and reports a running one.
/// `unprivileged` (tests): the home to use. Commands then run as the current user, and the
/// helper's files lie in `<home>/hyperhq-root`.
pub async fn run(unprivileged: Option<&Path>, shutdown: impl Future<Output = ()>) -> anyhow::Result<()> {
    // Before anything else, so the wrong user reads, sends and starts nothing.
    let euid = geteuid().as_raw();
    check_user(euid, unprivileged.is_some())?;
    let dir = unprivileged.map_or_else(|| PathBuf::from(ROOT_DIR), |h| h.join("hyperhq-root"));
    let cfg = parse_config(&read_private(&dir, "root.toml", euid)?).context("root.toml")?;
    let helper = Helper {
        token: read_private(&dir, "token", euid)?.trim().to_owned(),
        user: account(&cfg.user, unprivileged)?,
        server: cfg.server,
        id: crate::db::new_id(),
        polls: AtomicU64::new(0),
        http: reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
    };
    std::env::set_current_dir("/")?;
    tracing::info!(server = %helper.server, user = %helper.user.name, "the root helper is running");

    let stopping = watch::Sender::new(false);
    // Why the current command must stop; a new sender for each command.
    let current: Mutex<Option<watch::Sender<Option<&'static str>>>> = Mutex::new(None);
    let lock = || current.lock().unwrap_or_else(|p| p.into_inner());
    let work = async {
        while !*stopping.borrow() {
            let mut ending = stopping.subscribe();
            let job = tokio::select! {
                biased;
                _ = ending.wait_for(|s| *s) => return,
                job = helper.next() => job,
            };
            let stop = watch::Sender::new(None);
            *lock() = Some(stop.clone());
            helper.handle(&job, &stop, &stopping).await;
            *lock() = None;
        }
    };
    let ask_to_stop = async {
        shutdown.await;
        stopping.send_replace(true);
        if let Some(stop) = &*lock() {
            set(stop, "the helper was stopped");
        }
        std::future::pending::<()>().await
    };
    tokio::select! {
        () = work => {}
        () = ask_to_stop => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::PathBuf;

    use super::*;

    /// A home with `hyperhq/tasks/t/repo`, by its real path.
    fn home() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().canonicalize().unwrap();
        std::fs::create_dir_all(home.join("hyperhq/tasks/t/repo")).unwrap();
        (d, home)
    }

    #[test]
    fn helper_refuses_the_wrong_user() {
        assert!(check_user(0, false).is_ok());
        assert!(check_user(501, true).is_ok());
        assert!(check_user(501, false).is_err(), "it could not run anything as root");
        assert!(check_user(0, true).is_err(), "tests never run as root");
    }

    #[test]
    fn the_workdir_is_opened_without_following_links() {
        let (_d, home) = home();
        let tasks = home.join("hyperhq/tasks");
        for ok in ["t", "t/repo"] {
            let dir = open_workdir(&home, &tasks.join(ok)).unwrap();
            let want = std::fs::metadata(tasks.join(ok)).unwrap().ino();
            assert_eq!(nix::sys::stat::fstat(&dir).unwrap().st_ino, want, "{ok}");
        }
        std::fs::create_dir_all(home.join("hyperhq/runs/r")).unwrap();
        std::fs::write(tasks.join("file"), "").unwrap();
        for bad in [
            tasks.clone(),
            tasks.join("t/../t"),
            tasks.join("t/./repo"),
            tasks.join("../runs/r"),
            tasks.join("missing"),
            tasks.join("file"),
            PathBuf::from(format!("{}//t", tasks.display())),
            PathBuf::from(format!("{}/t/", tasks.display())),
            home.join("hyperhq/runs/r"),
            home.join("hyperhq/tasks-other/t"),
            PathBuf::from("hyperhq/tasks/t"),
            PathBuf::from("/Users/someone/hyperhq/tasks/t"),
            PathBuf::from("/"),
        ] {
            assert!(open_workdir(&home, &bad).is_err(), "{}", bad.display());
        }
        // A link in each place.
        for (link, workdir) in [
            ("hyperhq/tasks/t/repo", "hyperhq/tasks/t/repo"),
            ("hyperhq/tasks/t", "hyperhq/tasks/t/repo"),
            ("hyperhq/tasks", "hyperhq/tasks/t/repo"),
            ("hyperhq", "hyperhq/tasks/t/repo"),
        ] {
            let (_d, home) = self::home();
            let real = home.join("moved");
            std::fs::rename(home.join(link), &real).unwrap();
            symlink(&real, home.join(link)).unwrap();
            assert!(home.join(workdir).is_dir(), "the link leads there");
            assert!(open_workdir(&home, &home.join(workdir)).is_err(), "{link}");
        }
    }

    #[test]
    fn a_folder_swapped_after_opening_is_not_used() {
        let (_d, home) = home();
        let repo = home.join("hyperhq/tasks/t/repo");
        let before = std::fs::metadata(&repo).unwrap().ino();
        let dir = open_workdir(&home, &repo).unwrap();
        std::fs::rename(&repo, home.join("old")).unwrap();
        symlink("/etc", &repo).unwrap();
        assert_eq!(nix::sys::stat::fstat(&dir).unwrap().st_ino, before);
    }

    #[test]
    fn admin_and_root_get_their_own_ids_and_environment() {
        let user = Account {
            name: "admin".into(),
            ids: Some((501, 80)),
            home: "/Users/admin".into(),
        };
        let env = |s: &Spec, k: &str| s.env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        let root = spec("root", &user).unwrap();
        assert_eq!(root.ids, None, "it stays root");
        for (k, v) in [
            ("HOME", "/var/root"),
            ("USER", "root"),
            ("LOGNAME", "root"),
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
        ] {
            assert_eq!(env(&root, k).as_deref(), Some(v));
        }
        let admin = spec("admin", &user).unwrap();
        assert_eq!(admin.ids, Some((501, 80)));
        for (k, v) in [
            ("HOME", "/Users/admin"),
            ("USER", "admin"),
            ("LOGNAME", "admin"),
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin"),
        ] {
            assert_eq!(env(&admin, k).as_deref(), Some(v));
        }
        assert_eq!((root.env.len(), admin.env.len()), (4, 4), "nothing else");
        for other in ["", "Root", "admin ", "nobody"] {
            assert!(spec(other, &user).is_err(), "never root by default: {other:?}");
        }
    }

    #[test]
    fn files_others_can_read_or_replace_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("root");
        let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("token"), "secret\n").unwrap();
        mode(&dir, 0o700);
        mode(&dir.join("token"), 0o600);
        let me = nix::unistd::geteuid().as_raw();
        let read = || read_private(&dir, "token", me);
        assert_eq!(read().unwrap(), "secret\n");
        assert!(read_private(&dir, "token", me + 1).is_err(), "someone else's");
        for m in [0o640, 0o604, 0o620] {
            mode(&dir.join("token"), m);
            assert!(read().is_err(), "file {m:o}");
        }
        mode(&dir.join("token"), 0o600);
        for m in [0o750, 0o705, 0o770] {
            mode(&dir, m);
            assert!(read().is_err(), "folder {m:o}");
        }
        mode(&dir, 0o700);
        std::fs::rename(dir.join("token"), dir.join("real")).unwrap();
        symlink("real", dir.join("token")).unwrap();
        assert!(read().is_err(), "the file is a link");
        std::fs::remove_file(dir.join("token")).unwrap();
        std::fs::create_dir(dir.join("token")).unwrap();
        assert!(read().is_err(), "not a file");
        std::fs::remove_dir(dir.join("token")).unwrap();
        std::fs::rename(dir.join("real"), dir.join("token")).unwrap();
        assert!(read().is_ok());
        let link = d.path().join("link");
        symlink(&dir, &link).unwrap();
        assert!(read_private(&link, "token", me).is_err(), "the folder is a link");
    }

    #[test]
    fn only_https_unless_allowed() {
        let server = |text: &str| parse_config(text).map(|c| c.server);
        assert_eq!(
            server("server = 'https://hq.example/'\nuser = 'admin'").unwrap(),
            "https://hq.example"
        );
        assert!(server("server = 'http://hq.example'\nuser = 'admin'").is_err());
        assert!(server("server = 'http://hq.example'\nuser = 'admin'\nallow_http = true").is_ok());
        for other in ["ftp://hq.example", "hq.example", "file:///etc", ""] {
            let text = format!("server = '{other}'\nuser = 'admin'\nallow_http = true");
            assert!(server(&text).is_err(), "{other}");
        }
        assert!(server("server = 'https://hq.example'\nuser = 'admin'\nsudoers = 'x'").is_err());
        assert!(server("server = 'https://hq.example'").is_err(), "no user");
    }

    /// Runs `command` as this test's user, in this test's folder.
    async fn sh(command: &str, limit: Duration, stop: &watch::Sender<Option<&'static str>>) -> Value {
        let spec = Spec {
            ids: None,
            env: vec![("PATH", "/usr/bin:/bin".into())],
        };
        execute(command, &spec, None, limit, stop.subscribe()).await
    }

    const LONG: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn a_command_returns_both_outputs_its_code_and_its_signal() {
        let none = watch::Sender::new(None);
        let r = sh("echo out; echo err >&2; exit 3", LONG, &none).await;
        assert_eq!(
            r,
            json!({"exit_code": 3, "signal": null, "note": null, "output": "out\nerr\n"})
        );
        let r = sh("kill -9 $$", LONG, &none).await;
        assert_eq!((&r["exit_code"], &r["signal"]), (&Value::Null, &json!(9)), "{r}");
        let r = sh("cat; env", LONG, &none).await;
        assert_eq!(r["exit_code"], 0, "stdin is empty: {r}");
        assert!(!r["output"].as_str().unwrap().contains("CARGO"), "{r}");
        let r = sh(
            "i=0; while [ $i -lt 5000 ]; do echo 0123456789; i=$((i+1)); done; echo END",
            LONG,
            &none,
        )
        .await;
        let out = r["output"].as_str().unwrap();
        assert!(out.len() == OUTPUT_MAX && out.ends_with("END\n"), "{}", out.len());
    }

    #[tokio::test]
    async fn a_command_over_its_time_limit_is_stopped() {
        let begun = std::time::Instant::now();
        let none = watch::Sender::new(None);
        let r = sh("echo begun; sleep 30 & sleep 30", Duration::from_secs(1), &none).await;
        assert!(begun.elapsed() < Duration::from_secs(8), "{:?}", begun.elapsed());
        assert_eq!(
            (&r["note"], &r["output"]),
            (&json!("stopped after 1 s"), &json!("begun\n"))
        );
        assert_eq!(r["signal"], 15);
    }

    #[tokio::test]
    async fn a_stopped_command_ends_and_one_stopped_before_never_starts() {
        let d = tempfile::tempdir().unwrap();
        let stop = watch::Sender::new(None);
        let (r, _) = tokio::join!(sh("sleep 30", LONG, &stop), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            stop.send_replace(Some("its run ended"));
        });
        assert_eq!(r["note"], "stopped: its run ended");
        let file = d.path().join("ran");
        let r = sh(&format!("touch '{}'", file.display()), LONG, &stop).await;
        assert_eq!(r["note"], "not started: its run ended");
        assert!(!file.exists() && r["exit_code"].is_null());
    }

    #[tokio::test]
    async fn what_stays_in_the_group_is_ended_and_does_not_hold_up_the_result() {
        let begun = std::time::Instant::now();
        let none = watch::Sender::new(None);
        let r = sh("sleep 30 & echo $!", LONG, &none).await;
        assert!(begun.elapsed() < Duration::from_secs(8), "{:?}", begun.elapsed());
        assert_eq!(r["exit_code"], 0);
        let pid: i32 = r["output"].as_str().unwrap().trim().parse().unwrap();
        let gone = || {
            let out = std::process::Command::new("/bin/ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            stat.is_empty() || stat.starts_with('Z')
        };
        for _ in 0..50 {
            if gone() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("sleep {pid} is still running");
    }

    /// Runs the test `name` again as a process of its own, where it may change its folder: in this
    /// one, other tests run at the same time. True in that process.
    fn in_own_process(name: &str) -> bool {
        if std::env::var("HYPERHQ_OWN_PROCESS").as_deref() == Ok(name) {
            return true;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([&format!("runner::root::tests::{name}"), "--exact", "--nocapture"])
            .env("HYPERHQ_OWN_PROCESS", name)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && text.contains("1 passed"),
            "{text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        false
    }

    #[tokio::test]
    async fn a_command_starts_in_the_folder_that_was_opened() {
        if !in_own_process("a_command_starts_in_the_folder_that_was_opened") {
            return;
        }
        let (_d, home) = home();
        let repo = home.join("hyperhq/tasks/t/repo");
        let dir = open_workdir(&home, &repo).unwrap();
        let (old, other) = (home.join("old"), home.join("other"));
        std::fs::create_dir(&other).unwrap();
        std::fs::rename(&repo, &old).unwrap();
        symlink(&other, &repo).unwrap();
        let spec = Spec {
            ids: None,
            env: vec![("PATH", "/usr/bin:/bin".into())],
        };
        let stop = watch::Sender::new(None);
        let r = execute("touch here; pwd -P", &spec, Some(&dir), LONG, stop.subscribe()).await;
        assert_eq!(r["output"], format!("{}\n", old.display()), "{r}");
        assert!(old.join("here").exists() && !other.join("here").exists());
        assert_eq!(
            std::env::current_dir().unwrap(),
            Path::new("/"),
            "and the helper left it"
        );
    }

    fn test_helper(server: String) -> Helper {
        Helper {
            server,
            id: crate::db::new_id(),
            polls: AtomicU64::new(0),
            token: "t".into(),
            user: Account {
                name: "me".into(),
                ids: None,
                home: PathBuf::new(),
            },
            http: reqwest::Client::new(),
        }
    }

    /// A server that answers each poll with the next of `polls` (then with the last one), and a
    /// helper for it. Returns the results it got.
    async fn against(polls: Vec<(u16, Value)>, job: Job, home: &Path) -> Vec<Value> {
        use axum::http::StatusCode;
        use axum::{Json, Router, routing::post};
        let results = Arc::new(Mutex::new(Vec::new()));
        let (polls, got) = (Arc::new(Mutex::new((0, polls))), results.clone());
        let listed = Arc::new(Mutex::new(Vec::new()));
        let seen = listed.clone();
        // Checked at the end: the helper would retry a failed answer for ever.
        let poll = move |Json(b): Json<Value>| async move {
            seen.lock().unwrap().push(b["running"].clone());
            let mut g = polls.lock().unwrap();
            let (code, answer) = g.1[g.0.min(g.1.len() - 1)].clone();
            g.0 += 1;
            (StatusCode::from_u16(code).unwrap(), Json(answer))
        };
        let result = move |Json(b): Json<Value>| async move {
            got.lock().unwrap().push(b);
            StatusCode::NO_CONTENT
        };
        let app = Router::new()
            .route("/api/company/runner/root/poll", post(poll))
            .route("/api/company/runner/root/commands/c1/result", post(result));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let mut helper = test_helper(server);
        helper.user.home = home.to_owned();
        let (stop, stopping) = (watch::Sender::new(None), watch::Sender::new(false));
        tokio::time::timeout(LONG, helper.handle(&job, &stop, &stopping))
            .await
            .expect("the helper ends");
        let listed = listed.lock().unwrap();
        assert!(
            !listed.is_empty() && listed.iter().all(|id| id == "c1"),
            "listed in every poll: {listed:?}"
        );
        results.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn each_poll_says_which_helper_sent_it_and_its_number() {
        use axum::{Json, Router, routing::post};
        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let got = seen.clone();
        let poll = move |Json(body): Json<Value>| async move {
            got.lock().unwrap().push(body);
            Json(json!({}))
        };
        let app = Router::new().route("/api/company/runner/root/poll", post(poll));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let (a, b) = (test_helper(server.clone()), test_helper(server));
        for helper in [&a, &a, &b] {
            helper.poll(None, 0).await.unwrap();
        }
        let seen = seen.lock().unwrap();
        assert!(seen[0]["helper"].is_string(), "{seen:?}");
        assert_eq!(seen[0]["helper"], seen[1]["helper"]);
        assert_ne!(seen[0]["helper"], seen[2]["helper"], "a new process");
        assert!(seen[0]["seq"].as_u64().unwrap() < seen[1]["seq"].as_u64().unwrap());
    }

    #[tokio::test]
    async fn a_command_starts_only_after_the_server_said_it_still_may() {
        if !in_own_process("a_command_starts_only_after_the_server_said_it_still_may") {
            return;
        }
        let (_d, home) = home();
        let workdir = home.join("hyperhq/tasks/t");
        let job = || Job {
            id: "c1".into(),
            run_as: "admin".into(),
            command: "/usr/bin/touch ran".into(),
            workdir: workdir.clone(),
        };
        let answer = |cancel: bool| (200, json!({"command": null, "cancel": cancel}));
        for (polls, why) in [
            (vec![answer(true)], "its run ended"),
            (vec![(401, json!({}))], "token"),
            // An error says nothing: it asks again.
            (vec![(502, json!({})), answer(true)], "its run ended"),
        ] {
            let got = against(polls, job(), &home).await;
            assert_eq!(got.len(), 1, "{got:?}");
            let note = got[0]["note"].as_str().unwrap();
            assert!(note.starts_with("not started: ") && note.contains(why), "{note}");
            assert!(!workdir.join("ran").exists(), "{why}");
        }
        let got = against(vec![(502, json!({})), answer(false)], job(), &home).await;
        assert_eq!(got[0]["exit_code"], 0, "{got:?}");
        assert!(workdir.join("ran").exists());
    }
}
