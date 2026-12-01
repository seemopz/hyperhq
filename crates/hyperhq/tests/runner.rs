//! End-to-end: the real front and worker with a real `hyperhq runner --no-sandbox` dialling in
//! over HTTP, running the fake claude CLI (mac remote runner design 2026-11-20, slice S3).

mod support;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use support::{Stack, wait_for};

/// A runner process. When a test ends, also by a failure, the runner is killed, and so are the
/// CLIs it noted: a killed runner does not end them.
struct Running {
    child: Child,
    home: PathBuf,
}

impl std::ops::Deref for Running {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.child
    }
}

impl std::ops::DerefMut for Running {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // The runner of `a_runner_whose_launcher_is_gone_stops` is not our child. Its home is in
        // its command line, so a reused pid is left alone.
        if let Ok(pid) = std::fs::read_to_string(self.home.join("runner.pid"))
            && let Ok(ps) = Command::new("/bin/ps")
                .args(["-o", "command=", "-p", pid.trim()])
                .output()
            && String::from_utf8_lossy(&ps.stdout).contains(&self.home.display().to_string())
        {
            let _ = Command::new("/bin/kill").args(["-9", pid.trim()]).status();
        }
        let pids = std::fs::read_dir(self.home.join("hyperhq/pids"));
        for e in pids.into_iter().flatten().flatten() {
            let text = std::fs::read_to_string(e.path()).unwrap_or_default();
            if let Some(pgid) = text.split(' ').next().and_then(|p| p.parse().ok()).filter(|p| *p > 1) {
                let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pgid), nix::sys::signal::Signal::SIGKILL);
            }
        }
    }
}

/// A paired runner `name` with its own home folder; returns the home and the running runner.
async fn start_runner(s: &Stack, name: &str, extra: &str) -> (tempfile::TempDir, Running) {
    start_runner_with(s, name, extra, &["--no-sandbox"]).await
}

async fn start_runner_with(s: &Stack, name: &str, extra: &str, flags: &[&str]) -> (tempfile::TempDir, Running) {
    let code = s.api("POST", "/runners", json!({"name": name})).await["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let base = format!("http://127.0.0.1:{}", s.port);
    let r = reqwest::Client::new()
        .post(format!("{base}/api/company/runner/pair"))
        .bearer_auth(&code)
        .json(&json!({"password": "pw"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let tokens = r.json::<Value>().await.unwrap();
    let token = tokens["token"].as_str().unwrap();
    let home = tempfile::Builder::new().prefix("ghr").tempdir_in("/tmp").unwrap();
    write_helper_files(home.path(), &base, tokens["root_token"].as_str().unwrap());
    let data = home.path().join("hyperhq");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("token"), token).unwrap();
    std::fs::write(
        data.join("runner.toml"),
        format!("server = {base:?}\nclaude = {:?}\n{extra}\n", support::fake_bin()),
    )
    .unwrap();
    let child = Command::new(support::hyperhq_bin())
        .arg("runner")
        .args(flags)
        .arg("--home")
        .arg(home.path())
        .env("PATH", "/usr/bin:/bin")
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let running = Running {
        child,
        home: home.path().to_owned(),
    };
    let me = s;
    wait_for("the runner online", || async move {
        let (_, list) = me.front_get("/api/company/runners").await;
        list.as_array()?.iter().any(|r| r["online"] == true).then_some(())
    })
    .await;
    (home, running)
}

/// What the root helper reads, as `hyperhq mac setup` writes it.
fn write_helper_files(home: &Path, server: &str, token: &str) {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = home.join("hyperhq-root");
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let me = nix::unistd::User::from_uid(nix::unistd::getuid())
        .unwrap()
        .unwrap()
        .name;
    let toml = format!("server = {server:?}\nuser = {me:?}\nallow_http = true\n");
    for (file, text) in [("root.toml", toml.as_str()), ("token", token)] {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(file))
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }
}

/// The root helper, which never runs as root here. It is killed when the test ends, and so are
/// the processes whose pids its commands wrote to `pids` in their folder.
struct HelperProcess {
    child: Child,
    home: PathBuf,
}

impl HelperProcess {
    fn start(home: &Path) -> HelperProcess {
        let child = Command::new(support::hyperhq_bin())
            .args(["runner", "--root", "--unprivileged", "--home"])
            .arg(home)
            .env("CANARY", "from-the-helper")
            .env("RUST_LOG", "warn")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        HelperProcess {
            child,
            home: home.to_owned(),
        }
    }

    async fn online(home: &Path, s: &Stack) -> HelperProcess {
        let helper = HelperProcess::start(home);
        wait_for("the helper online", || async move {
            let (_, list) = s.front_get("/api/company/runners").await;
            list[0]["root_last_poll_ms"].as_i64()
        })
        .await;
        helper
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for task in std::fs::read_dir(self.home.join("hyperhq/tasks"))
            .into_iter()
            .flatten()
            .flatten()
        {
            for pid in noted_pids(&task.path()) {
                // Only a `sleep` the test started: a reused pid is left alone.
                let ps = Command::new("/bin/ps")
                    .args(["-o", "command=", "-p", &pid.to_string()])
                    .output();
                if ps.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == SLEEP) {
                    let _ = Command::new("/bin/kill").args(["-9", &pid.to_string()]).status();
                }
            }
        }
    }
}

const SLEEP: &str = "sleep 321";

fn noted_pids(task_dir: &Path) -> Vec<u32> {
    let text = std::fs::read_to_string(task_dir.join("pids")).unwrap_or_default();
    text.lines().filter_map(|l| l.parse().ok()).collect()
}

/// A task for `agent` that asks for `command`, which an admin allows.
async fn allowed_command(s: &Stack, agent: &str, command: &str) -> String {
    let task = json!({"title": "Sudo", "description": command, "assignee_agent_id": agent});
    let t = s.api("POST", "/tasks", task).await["id"].as_str().unwrap().to_owned();
    let tr = &t;
    let id = wait_for("the request", || async move {
        let (_, list) = s.front_get("/api/company/approvals").await;
        let a = list
            .as_array()?
            .iter()
            .find(|a| a["task_id"] == tr.as_str() && a["status"] == "pending")?;
        assert_eq!(a["input"]["command"], command);
        Some(a["id"].as_str()?.to_owned())
    })
    .await;
    s.api("POST", &format!("/approvals/{id}/decide"), json!({"allow": true}))
        .await;
    t
}

/// The pids a command noted, once there are `n`.
async fn command_pids(home: &Path, task: &str, n: usize) -> Vec<u32> {
    let dir = runner_task_dir(home, task);
    wait_for("the command's pids", || {
        let pids = noted_pids(&dir);
        async move { (pids.len() == n).then_some(pids) }
    })
    .await
}

#[tokio::test]
async fn an_approved_command_runs_in_the_task_folder_and_its_output_returns() {
    let s = Stack::start("").await;
    let (home, mut runner) = start_runner(&s, "mac", "").await;
    let mut helper = HelperProcess::online(home.path(), &s).await;
    let a = mac_agent(&s, "ios", "request_sudo").await;
    let t = allowed_command(&s, &a, "pwd; echo out; echo err >&2; env; exit 3").await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "success", "{run}");
    let answer = std::fs::read_to_string(s.task_dir(&t).join("results/sudo.txt")).unwrap();
    let folder = runner_task_dir(&home.path().canonicalize().unwrap(), &t);
    assert!(answer.contains("Exit code: 3"), "{answer}");
    assert!(
        answer.contains(&format!("{}\nout\nerr\n", folder.display())),
        "{answer}"
    );
    assert!(answer.contains("HOME=/var/root"), "{answer}");
    assert!(!answer.contains("from-the-helper"), "{answer}");
    let db = s.dir.path().join("data/companies/lab/company.db");
    let db = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let confirmed: bool = db
        .query_row("SELECT delivered_ms IS NOT NULL FROM sudo_commands", [], |r| r.get(0))
        .unwrap();
    assert!(confirmed, "the bridge confirmed it through the front");
    support::terminate(&mut helper.child);
    support::terminate(&mut runner);
}

#[tokio::test]
async fn stopping_the_run_ends_its_command() {
    let s = Stack::start("").await;
    let (home, mut runner) = start_runner(&s, "mac", "").await;
    let _helper = HelperProcess::online(home.path(), &s).await;
    let a = mac_agent(&s, "ios", "request_sudo").await;
    let command = format!("echo $$ > pids; {SLEEP} & echo $! >> pids; wait");
    let t = allowed_command(&s, &a, &command).await;
    let pids = command_pids(home.path(), &t, 2).await;
    assert!(pids.iter().all(|p| alive(*p)));
    let run = s.runs(&t).await[0]["id"].as_str().unwrap().to_owned();
    let begun = std::time::Instant::now();
    s.api("POST", &format!("/runs/{run}/stop"), Value::Null).await;
    let pids = &pids;
    wait_for("the command's processes to end", || async move {
        (!pids.iter().any(|p| alive(*p))).then_some(())
    })
    .await;
    assert!(begun.elapsed() < Duration::from_secs(15), "{:?}", begun.elapsed());
    assert_eq!(s.wait_run_outcome(&t).await["outcome"], "stopped");
    support::terminate(&mut runner);
}

#[tokio::test]
async fn a_restarted_helper_does_not_run_a_command_again() {
    let s = Stack::start("").await;
    let (home, mut runner) = start_runner(&s, "mac", "").await;
    let mut helper = HelperProcess::online(home.path(), &s).await;
    let a = mac_agent(&s, "ios", "request_sudo").await;
    let command = format!("echo ran >> ran; {SLEEP} & echo $! > pids; wait");
    let t = allowed_command(&s, &a, &command).await;
    command_pids(home.path(), &t, 1).await;
    helper.child.kill().unwrap();
    helper.child.wait().unwrap();
    let _next = HelperProcess::start(home.path());
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "success", "{run}");
    let answer = std::fs::read_to_string(s.task_dir(&t).join("results/sudo.txt")).unwrap();
    assert!(answer.contains("It may have run, fully or in part."), "{answer}");
    // Long enough for a few polls.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let ran = std::fs::read_to_string(runner_task_dir(home.path(), &t).join("ran")).unwrap();
    assert_eq!(ran, "ran\n");
    support::terminate(&mut runner);
}

#[tokio::test]
async fn a_stopped_helper_ends_and_reports_its_command() {
    let s = Stack::start("").await;
    let (home, mut runner) = start_runner(&s, "mac", "").await;
    let mut helper = HelperProcess::online(home.path(), &s).await;
    let a = mac_agent(&s, "ios", "request_sudo").await;
    let command = format!("{SLEEP} & echo $! > pids; echo begun; wait");
    let t = allowed_command(&s, &a, &command).await;
    let pids = command_pids(home.path(), &t, 1).await;
    support::terminate(&mut helper.child);
    assert!(!alive(pids[0]));
    s.wait_run_outcome(&t).await;
    let answer = std::fs::read_to_string(s.task_dir(&t).join("results/sudo.txt")).unwrap();
    assert!(answer.contains("stopped: the helper was stopped"), "{answer}");
    support::terminate(&mut runner);
}

async fn mac_agent(s: &Stack, name: &str, scenario: &str) -> String {
    let md = format!(
        "---\nname: {name}\nmodel: fake:{scenario}\nrun_on: mac\nlimits: {{silence_timeout_min: 0, max_run_min: 0}}\n---\nYou are a test agent."
    );
    s.api("POST", "/agents/import", json!({"agent_md": md})).await["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn records(dir: &Path) -> Vec<Value> {
    support::fake_records(dir)
}

fn runner_task_dir(home: &Path, task: &str) -> PathBuf {
    home.join("hyperhq/tasks").join(task)
}

#[tokio::test]
async fn a_run_on_agent_runs_on_the_runner_and_its_results_arrive() {
    let s = Stack::start("").await;
    let (home, mut runner) = start_runner(&s, "mac", "path = \"/for-runs:/usr/bin:/bin\"").await;
    let a = mac_agent(&s, "ios", "attachments").await;
    let t = s.task(Some(&a)).await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "success", "{run}");
    let answer = s.task_dir(&t).join("results/answer.txt");
    assert_eq!(std::fs::read_to_string(answer).unwrap(), "The code is 4711.\nGrüße\n");
    let rec = records(&runner_task_dir(home.path(), &t));
    assert_eq!(rec.len(), 1, "the CLI ran on the runner, in the runner's task folder");
    let env_home = rec[0]["env"]["HOME"].as_str().unwrap().to_owned();
    assert!(
        env_home.starts_with(
            &home
                .path()
                .canonicalize()
                .unwrap()
                .join("hyperhq/runs")
                .display()
                .to_string()
        ),
        "{env_home}"
    );
    assert_eq!(
        rec[0]["env"]["PATH"], "/for-runs:/usr/bin:/bin",
        "the PATH for runs, not the runner's"
    );
    assert!(
        !s.task_dir(&t).join(".fake-claude").exists(),
        "nothing ran on the server"
    );
    assert!(
        !home.path().join("hyperhq/baselines").exists(),
        "the cleanup is off unless runner.toml turns it on"
    );
    let runs_dir = home.path().join("hyperhq/runs");
    let left = std::fs::read_dir(&runs_dir).map(|d| d.count()).unwrap_or(0);
    assert_eq!(left, 0, "the run's private folder (token, secrets) is gone");
    support::terminate(&mut runner);
}

#[tokio::test]
async fn an_agent_on_the_runner_reaches_hyperhq_tools() {
    let s = Stack::start("").await;
    let (_home, mut runner) = start_runner(&s, "mac", "").await;
    let lead = mac_agent(&s, "lead", "delegate").await;
    s.agent("helper", "fake:success", Value::Null).await;
    let t = s.task(Some(&lead)).await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "success", "{run}");
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert!(
        view["children"][0].is_string(),
        "create_subtask went through the front: {view}"
    );
    support::terminate(&mut runner);
}

#[tokio::test]
async fn the_stop_button_stops_a_run_on_the_runner() {
    let s = Stack::start("").await;
    let (_home, mut runner) = start_runner(&s, "mac", "").await;
    let a = mac_agent(&s, "ios", "sigint_graceful").await;
    let t = s.task(Some(&a)).await;
    let (me, tr) = (&s, &t);
    let run_id = wait_for("run running", || async move {
        me.runs(tr)
            .await
            .into_iter()
            .find(|r| r["status"] == "running")
            .map(|r| r["id"].as_str().unwrap().to_owned())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    s.api("POST", &format!("/runs/{run_id}/stop"), Value::Null).await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "stopped", "{run}");
    support::terminate(&mut runner);
}

#[tokio::test]
async fn a_runner_cut_off_from_the_server_stops_its_run_and_uploads_when_back() {
    let mut s = Stack::start("").await;
    let (home, mut runner) = start_runner(&s, "mac", "lost_after_secs = 2").await;
    let a = mac_agent(&s, "ios", "results_then_hang").await;
    let t = s.task(Some(&a)).await;
    let rec_dir = runner_task_dir(home.path(), &t);
    let rd = rec_dir.clone();
    wait_for("the CLI started on the runner", || {
        let rd = rd.clone();
        async move { rd.join("results/partial.txt").exists().then_some(()) }
    })
    .await;
    let mut front = s.front.take().unwrap();
    support::terminate(&mut front);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        !s.task_dir(&t).join("results/partial.txt").exists(),
        "not uploaded while cut off"
    );
    let left = std::fs::read_dir(home.path().join("hyperhq/runs"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(
        left, 0,
        "the stopped run's secrets are gone while the server is out of reach"
    );
    s.front = Some(s.spawn(&["front"]));
    s.wait_healthy().await;
    let server_file = s.task_dir(&t).join("results/partial.txt");
    let sf = server_file.clone();
    wait_for("the result uploaded once the server is back", || {
        let sf = sf.clone();
        async move { sf.exists().then_some(()) }
    })
    .await;
    assert_eq!(std::fs::read_to_string(server_file).unwrap(), "half done\n");
    support::terminate(&mut runner);
}

#[tokio::test]
async fn a_file_the_server_refuses_does_not_block_the_runner() {
    let s = Stack::start("").await;
    let (_home, mut runner) = start_runner(&s, "mac", "").await;
    let a = mac_agent(&s, "ios", "results_bad_name").await;
    let t = s.task(Some(&a)).await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "success", "{run}");
    assert!(
        s.task_dir(&t).join("results/ok.txt").exists(),
        "the good file still arrives"
    );
    assert!(!s.task_dir(&t).join("results/.claude").exists());
    let t2 = s.task(Some(&a)).await;
    assert_eq!(
        s.wait_run_outcome(&t2).await["outcome"],
        "success",
        "the runner takes the next run"
    );
    support::terminate(&mut runner);
}

/// Starts a runner in an existing home, as launchd would after a crash.
fn restart_runner(home: &Path) -> Running {
    let child = Command::new(support::hyperhq_bin())
        .args(["runner", "--no-sandbox", "--home"])
        .arg(home)
        .env("PATH", "/usr/bin:/bin")
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    Running {
        child,
        home: home.to_owned(),
    }
}

/// Whether `pid` still runs (a zombie has ended).
fn alive(pid: u32) -> bool {
    let out = Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    !stat.is_empty() && !stat.starts_with('Z')
}

/// The pid of the one CLI that ran for `task` on the runner.
async fn cli_pid(home: &Path, task: &str) -> u32 {
    let dir = runner_task_dir(home, task).join(".fake-claude");
    wait_for("the CLI's record", || {
        let dir = dir.clone();
        async move {
            std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.strip_suffix(".json")?.parse().ok()
            })
        }
    })
    .await
}

#[tokio::test]
async fn a_second_runner_refuses_to_start_and_leaves_the_first_alone() {
    let s = Stack::start("").await;
    let (home, mut runner) = start_runner(&s, "mac", "").await;
    let a = mac_agent(&s, "ios", "results_then_hang").await;
    let t = s.task(Some(&a)).await;
    let pid = cli_pid(home.path(), &t).await;
    let runs = || std::fs::read_dir(home.path().join("hyperhq/runs")).unwrap().count();
    assert_eq!(runs(), 1);
    let mut second = restart_runner(home.path());
    let status = wait_for("the second runner to give up", || {
        let ended = second.try_wait().unwrap();
        async move { ended }
    })
    .await;
    assert!(!status.success());
    let mut err = String::new();
    std::io::Read::read_to_string(&mut second.stderr.take().unwrap(), &mut err).unwrap();
    assert!(err.contains("another runner is already running"), "{err}");
    assert!(alive(pid), "the first runner's CLI goes on");
    assert_eq!(runs(), 1, "and keeps its files");
    support::terminate(&mut runner);
}

#[tokio::test]
async fn a_killed_runner_leaves_no_cli_running_after_its_restart() {
    let s = Stack::start("").await;
    let (home, mut runner) = start_runner(&s, "mac", "").await;
    let a = mac_agent(&s, "ios", "results_then_hang").await;
    let t = s.task(Some(&a)).await;
    let pid = cli_pid(home.path(), &t).await;
    runner.kill().unwrap();
    runner.wait().unwrap();
    assert!(alive(pid), "nobody watches this CLI now");
    let mut again = restart_runner(home.path());
    wait_for("the leftover CLI to end", || async move { (!alive(pid)).then_some(()) }).await;
    support::terminate(&mut again);
}

/// Waits until the task's first run is requeued and checks that this cost it no attempt.
async fn requeued_without_an_attempt(s: &Stack, task: &str) {
    let runs = wait_for("the run requeued", || async move {
        let runs = s.runs(task).await;
        (runs.len() >= 2).then_some(runs)
    })
    .await;
    let first = runs.iter().find(|r| r["status"] == "finished").expect("finished");
    let next = runs.iter().find(|r| r["id"] != first["id"]).expect("another");
    assert_eq!(first["outcome"], "interrupted", "{runs:?}");
    assert_eq!(next["trigger"], "resume_after_host_lost", "{runs:?}");
    assert_eq!(next["attempt"], first["attempt"], "{runs:?}");
}

#[tokio::test]
async fn a_stopped_runner_ends_its_cli_and_its_run_is_requeued() {
    let s = Stack::start("").await;
    let (home, mut runner) = start_runner(&s, "mac", "").await;
    let a = mac_agent(&s, "ios", "results_then_hang").await;
    let t = s.task(Some(&a)).await;
    let pid = cli_pid(home.path(), &t).await;
    support::terminate(&mut runner);
    assert!(
        runner.try_wait().unwrap().unwrap().success(),
        "ended by itself, with exit code 0"
    );
    assert!(!alive(pid), "its CLI ended first");
    let left = std::fs::read_dir(home.path().join("hyperhq/runs")).unwrap().count();
    assert_eq!(left, 0, "the run's private folder (token, secrets) is gone");
    assert!(
        s.task_dir(&t).join("results/partial.txt").exists(),
        "the results were uploaded"
    );
    requeued_without_an_attempt(&s, &t).await;
}

#[tokio::test]
async fn a_runner_whose_launcher_is_gone_stops() {
    let s = Stack::start("").await;
    let (home, mut first) = start_runner(&s, "mac", "").await;
    support::terminate(&mut first);
    // A shell stands in for the launcher: the runner is its child and gets its pid.
    let pid_file = home.path().join("runner.pid");
    let script = format!(
        "'{}' runner --no-sandbox --launcher-pid $$ --home '{}' & echo $! > '{}'; wait",
        support::hyperhq_bin().display(),
        home.path().display(),
        pid_file.display()
    );
    let launcher = Command::new("/bin/sh")
        .args(["-c", &script])
        .env("PATH", "/usr/bin:/bin")
        .env("RUST_LOG", "warn")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut launcher = Running {
        child: launcher,
        home: home.path().to_owned(),
    };
    let a = mac_agent(&s, "ios", "results_then_hang").await;
    let t = s.task(Some(&a)).await;
    let cli = cli_pid(home.path(), &t).await;
    let runner: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    assert!(alive(runner), "it runs on while its launcher does");
    launcher.kill().unwrap();
    launcher.wait().unwrap();
    wait_for("the runner to end", || async move { (!alive(runner)).then_some(()) }).await;
    assert!(!alive(cli), "its CLI ended first");
    requeued_without_an_attempt(&s, &t).await;
}

/// The real Seatbelt sandbox (macOS): a run works in its folders, and a write to the runner's
/// token fails.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_sandboxed_runner_runs_and_refuses_escapes() {
    let s = Stack::start("").await;
    let (home, mut runner) = start_runner_with(&s, "mac", "", &[]).await;
    let (_, list) = s.front_get("/api/company/runners").await;
    assert_eq!(list[0]["state"]["sandbox"]["ok"], true, "the self-check passed: {list}");
    let a = mac_agent(&s, "ios", "attachments").await;
    let t = s.task(Some(&a)).await;
    assert_eq!(s.wait_run_outcome(&t).await["outcome"], "success");
    assert!(s.task_dir(&t).join("results/answer.txt").exists());
    let token = home.path().join("hyperhq/token");
    let before = std::fs::read_to_string(&token).unwrap();
    let b = mac_agent(&s, "thief", "escape_write").await;
    let t = s.task(Some(&b)).await;
    let run = s.wait_run_outcome(&t).await;
    assert_ne!(run["outcome"], "success", "{run}");
    assert_eq!(
        std::fs::read_to_string(&token).unwrap(),
        before,
        "the token is untouched"
    );
    support::terminate(&mut runner);
}
