//! Starts real `hyperhq front` and `hyperhq worker` processes against the fake claude CLI.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use hyperhq::uds::Client;
use serde_json::{Value, json};

pub fn hyperhq_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hyperhq"))
}

pub fn fake_bin() -> PathBuf {
    let bin = hyperhq_bin().parent().unwrap().join("fake-claude");
    assert!(
        bin.exists(),
        "run the suite with `cargo test --workspace` so fake-claude is built"
    );
    bin
}

pub const ADMIN_USERNAME: &str = "admin";
pub const ADMIN_PASSWORD: &str = "correct horse battery staple";

/// The one company every test stack runs.
pub const COMPANY: &str = "lab";

pub struct Stack {
    pub cookie: String,
    pub dir: tempfile::TempDir,
    pub config: PathBuf,
    pub port: u16,
    pub front: Option<Child>,
    pub workers: Vec<(String, Child)>,
}

/// Never the same port twice in one test binary: the system may offer it again before the first
/// stack's front has bound it, and then one test's requests are answered by another test's stack.
fn free_port() -> u16 {
    static GIVEN: std::sync::Mutex<std::collections::BTreeSet<u16>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    loop {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        if GIVEN.lock().unwrap().insert(port) {
            return port;
        }
    }
}

impl Stack {
    /// One company `lab`. `extra` is appended to the config file.
    pub async fn start(extra: &str) -> Stack {
        // Unix socket paths are limited to ~104 bytes on macOS, so keep the directory short.
        let dir = tempfile::Builder::new().prefix("ghq").tempdir_in("/tmp").unwrap();
        let port = free_port();
        let config = dir.path().join("hyperhq.toml");
        std::fs::write(
            &config,
            format!(
                "data_dir = {:?}\nrun_dir = {:?}\nclaude_bin = {:?}\ntick_ms = 100\nlimit_minute_ms = 500\ndev = true\n{extra}\n[front]\nlisten = \"127.0.0.1:{port}\"\n",
                dir.path().join("data"),
                dir.path().join("run"),
                fake_bin(),
            ),
        )
        .unwrap();
        admin(&config, &["company-add", COMPANY]);
        let mut add = Command::new(hyperhq_bin())
            .arg("--config")
            .arg(&config)
            .args([
                "admin",
                "user-add",
                ADMIN_USERNAME,
                "--email",
                "admin@example.org",
                "--name",
                "Admin",
                "--instance-admin",
            ])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            add.stdin
                .take()
                .unwrap()
                .write_all(format!("{ADMIN_PASSWORD}\n").as_bytes())
                .unwrap();
        }
        let out = add.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "user-add: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut stack = Stack {
            cookie: String::new(),
            dir,
            config,
            port,
            front: None,
            workers: vec![],
        };
        stack.front = Some(stack.spawn(&["front"]));
        stack.start_worker();
        stack.wait_healthy().await;
        stack.cookie = stack.login(ADMIN_USERNAME, ADMIN_PASSWORD).await.expect("admin login");
        stack
    }

    /// Logs in and returns the session cookie (`name=value`).
    pub async fn login(&self, username: &str, password: &str) -> Option<String> {
        let (status, headers, _) = self
            .raw_request(
                "POST",
                "/auth/login",
                json!({"username": username, "password": password}),
                None,
            )
            .await?;
        if status != 200 {
            return None;
        }
        let set = headers.get("set-cookie")?.to_str().ok()?;
        Some(set.split(';').next()?.to_owned())
    }

    pub fn spawn(&self, args: &[&str]) -> Child {
        Command::new(hyperhq_bin())
            .arg("--config")
            .arg(&self.config)
            .args(args)
            .env("PATH", "/usr/bin:/bin")
            .env("RUST_LOG", "warn")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    pub fn run_dir(&self) -> PathBuf {
        self.dir.path().join("run")
    }

    pub fn task_dir(&self, task: &str) -> PathBuf {
        self.dir
            .path()
            .join("data/companies")
            .join(COMPANY)
            .join("tasks")
            .join(task)
    }

    /// Direct client for a worker's socket.
    pub fn worker(&self) -> Client {
        Client::new(self.run_dir().join(format!("{COMPANY}.sock")))
    }

    /// Test stacks run without bubblewrap (`dev = true`), so `sandbox_off` is their only problem.
    pub async fn wait_healthy(&self) {
        let me = self;
        wait_for("front /health, only sandbox_off", || async move {
            let (_, h) = me.front_get("/health").await;
            (h["problems"] == json!(["sandbox_off"])).then_some(())
        })
        .await;
    }

    /// GET through the front's public TCP port.
    pub async fn front_get(&self, path: &str) -> (u16, Value) {
        self.front_request("GET", path, Value::Null).await
    }

    /// A request through the front's public port, as the logged-in admin.
    pub async fn front_request(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let cookie = (!self.cookie.is_empty()).then_some(self.cookie.as_str());
        match self.raw_request(method, path, body, cookie).await {
            Some((status, _, v)) => (status, v),
            None => (0, Value::Null),
        }
    }

    pub async fn raw_request(
        &self,
        method: &str,
        path: &str,
        body: Value,
        cookie: Option<&str>,
    ) -> Option<(u16, hyper::HeaderMap, Value)> {
        let (status, headers, bytes) = self.raw_bytes(method, path, body, cookie).await?;
        Some((status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
    }

    /// Like `raw_request`, with the body as sent (for downloads).
    pub async fn raw_bytes(
        &self,
        method: &str,
        path: &str,
        body: Value,
        cookie: Option<&str>,
    ) -> Option<(u16, hyper::HeaderMap, Bytes)> {
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", self.port)).await.ok()?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.ok()?;
        tokio::spawn(conn);
        let body = if body.is_null() {
            Bytes::new()
        } else {
            Bytes::from(body.to_string())
        };
        let mut req = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .header("content-type", "application/json");
        if let Some(c) = cookie {
            req = req.header("cookie", c);
        }
        let resp = sender.send_request(req.body(Full::new(body)).unwrap()).await.ok()?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.ok()?.to_bytes();
        Some((status, headers, bytes))
    }

    pub async fn api(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, v) = self.front_request(method, &format!("/api/company{path}"), body).await;
        assert!((200..300).contains(&status), "{method} {path} -> {status}: {v}");
        v
    }

    pub async fn agent(&self, name: &str, model: &str, config: Value) -> String {
        let a = self
            .api(
                "POST",
                "/agents",
                json!({"name": name, "model": model, "prompt": "You are a test agent.", "config": config}),
            )
            .await;
        a["id"].as_str().unwrap().to_owned()
    }

    pub async fn task(&self, agent: Option<&str>) -> String {
        let t = self
            .api(
                "POST",
                "/tasks",
                json!({"title": "Test task", "description": "Do it.", "assignee_agent_id": agent}),
            )
            .await;
        t["id"].as_str().unwrap().to_owned()
    }

    /// Empty while the worker is unreachable (e.g. restarting), so it can be polled.
    pub async fn runs(&self, task: &str) -> Vec<Value> {
        let (status, v) = self.front_get(&format!("/api/company/tasks/{task}/runs")).await;
        if status == 200 {
            v.as_array().cloned().unwrap_or_default()
        } else {
            vec![]
        }
    }

    pub async fn wait_run_outcome(&self, task: &str) -> Value {
        let me = self;
        wait_for("a finished run", || async move {
            me.runs(task).await.into_iter().find(|r| r["status"] == "finished")
        })
        .await
    }

    pub fn stop_worker(&mut self) {
        for (_, mut child) in self.workers.drain(..) {
            terminate(&mut child);
        }
    }

    pub fn start_worker(&mut self) {
        let w = self.spawn(&["worker", "--company", COMPANY]);
        self.workers.push((COMPANY.to_owned(), w));
    }
}

fn admin(config: &Path, args: &[&str]) {
    let out = Command::new(hyperhq_bin())
        .arg("--config")
        .arg(config)
        .arg("admin")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "admin {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

pub fn terminate(child: &mut Child) {
    let pid = nix::unistd::Pid::from_raw(child.id() as i32);
    let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM);
    for _ in 0..200 {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl Drop for Stack {
    fn drop(&mut self) {
        for (_, w) in &mut self.workers {
            terminate(w);
        }
        if let Some(f) = &mut self.front {
            terminate(f);
        }
    }
}

/// Polls `check` every 100 ms for up to 30 s.
pub async fn wait_for<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    for _ in 0..300 {
        if let Some(v) = check().await {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

/// The fake CLI's record of its invocations in a task folder.
pub fn fake_records(task_dir: &Path) -> Vec<Value> {
    let Ok(rd) = std::fs::read_dir(task_dir.join(".fake-claude")) else {
        return vec![];
    };
    let mut recs: Vec<(std::time::SystemTime, Value)> = rd
        .filter_map(|e| {
            let e = e.ok()?;
            let p = e.path();
            if p.extension()? != "json" {
                return None;
            }
            Some((
                e.metadata().ok()?.modified().ok()?,
                serde_json::from_slice(&std::fs::read(p).ok()?).ok()?,
            ))
        })
        .collect();
    recs.sort_by_key(|(t, _)| *t);
    recs.into_iter().map(|(_, v)| v).collect()
}
