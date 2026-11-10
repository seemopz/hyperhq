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

pub struct Stack {
    pub cookie: String,
    pub dir: tempfile::TempDir,
    pub config: PathBuf,
    pub port: u16,
    pub front: Option<Child>,
    pub workers: Vec<(String, Child)>,
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

impl Stack {
    /// `companies`: (slug, account). `extra` is appended to the config file.
    pub async fn start(companies: &[(&str, &str)], extra: &str) -> Stack {
        // Unix socket paths are limited to ~104 bytes on macOS, so keep the directory short.
        let dir = tempfile::Builder::new().prefix("ghq").tempdir_in("/tmp").unwrap();
        let port = free_port();
        let config = dir.path().join("hyperhq.toml");
        std::fs::write(
            &config,
            format!(
                "data_dir = {:?}\nrun_dir = {:?}\nclaude_bin = {:?}\ntick_ms = 100\nlimit_minute_ms = 500\n{extra}\n[front]\nlisten = \"127.0.0.1:{port}\"\n",
                dir.path().join("data"),
                dir.path().join("run"),
                fake_bin(),
            ),
        )
        .unwrap();
        let mut accounts: Vec<&str> = companies.iter().map(|(_, a)| *a).collect();
        accounts.sort();
        accounts.dedup();
        for a in accounts {
            admin(&config, &["account-add", a, "--kind", "subscription"]);
        }
        for (slug, acc) in companies {
            admin(&config, &["company-add", slug, "--account", acc]);
        }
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
        for (slug, _) in companies {
            let w = stack.spawn(&["worker", "--company", slug]);
            stack.workers.push((slug.to_string(), w));
        }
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

    pub fn task_dir(&self, company: &str, task: &str) -> PathBuf {
        self.dir
            .path()
            .join("data/companies")
            .join(company)
            .join("tasks")
            .join(task)
    }

    /// Direct client for a worker's socket.
    pub fn worker(&self, company: &str) -> Client {
        Client::new(self.run_dir().join(format!("{company}.sock")))
    }

    pub async fn wait_healthy(&self) {
        let me = self;
        wait_for("front /health 200", || async move {
            (me.front_get("/health").await.0 == 200).then_some(())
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
        Some((status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
    }

    pub async fn api(&self, company: &str, method: &str, path: &str, body: Value) -> Value {
        let (status, v) = self
            .front_request(method, &format!("/api/companies/{company}{path}"), body)
            .await;
        assert!((200..300).contains(&status), "{method} {path} -> {status}: {v}");
        v
    }

    pub async fn agent(&self, company: &str, name: &str, model: &str, config: Value) -> String {
        let a = self
            .api(
                company,
                "POST",
                "/agents",
                json!({"name": name, "model": model, "prompt": "You are a test agent.", "config": config}),
            )
            .await;
        a["id"].as_str().unwrap().to_owned()
    }

    pub async fn task(&self, company: &str, agent: Option<&str>) -> String {
        let t = self
            .api(
                company,
                "POST",
                "/tasks",
                json!({"title": "Test task", "description": "Do it.", "assignee_agent_id": agent}),
            )
            .await;
        t["id"].as_str().unwrap().to_owned()
    }

    /// Empty while the worker is unreachable (e.g. restarting), so it can be polled.
    pub async fn runs(&self, company: &str, task: &str) -> Vec<Value> {
        let (status, v) = self
            .front_get(&format!("/api/companies/{company}/tasks/{task}/runs"))
            .await;
        if status == 200 {
            v.as_array().cloned().unwrap_or_default()
        } else {
            vec![]
        }
    }

    pub async fn wait_run_outcome(&self, company: &str, task: &str) -> Value {
        let me = self;
        wait_for("a finished run", || async move {
            me.runs(company, task)
                .await
                .into_iter()
                .find(|r| r["status"] == "finished")
        })
        .await
    }

    pub fn stop_worker(&mut self, company: &str) {
        let i = self.workers.iter().position(|(s, _)| s == company).unwrap();
        let (_, mut child) = self.workers.remove(i);
        terminate(&mut child);
    }

    pub fn start_worker(&mut self, company: &str) {
        let w = self.spawn(&["worker", "--company", company]);
        self.workers.push((company.to_owned(), w));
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
    rd.filter_map(|e| {
        let p = e.ok()?.path();
        (p.extension()? == "json").then(|| serde_json::from_slice(&std::fs::read(p).ok()?).ok())?
    })
    .collect()
}
