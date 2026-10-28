//! End-to-end: real front and worker processes, fake claude CLI. One test per spec §17 scenario
//! and per Paperclip failure mode (spec §18) that M1 covers.

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::{Stack, fake_records, wait_for};

const ONE: &[(&str, &str)] = &[("lab", "acc")];

fn fixed(attempts: u32) -> Value {
    json!({"limits": {"silence_timeout_min": 1, "max_run_min": 0}, "retry": {"mode": "fixed", "attempts": attempts}})
}

#[tokio::test]
async fn task_run_succeeds_and_stores_events() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "worker", "fake:success", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    let run = s.wait_run_outcome("lab", &t).await;
    assert_eq!(run["outcome"], "success");
    let events = s
        .api(
            "lab",
            "GET",
            &format!("/runs/{}/events", run["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert!(events.as_array().unwrap().len() >= 3);
    let task = s.api("lab", "GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(
        task["comments"].as_array().unwrap().last().unwrap()["body"],
        "Done.",
        "report posted to the thread"
    );
    let (status, health) = s.front_get("/health").await;
    assert_eq!(status, 200, "{health}");
    assert_eq!(health["workers"][0]["reachable"], true);
}

/// Paperclip: `spawn E2BIG` — the whole comment history went into one environment variable.
#[tokio::test]
async fn oversized_history_runs_via_stdin() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "worker", "fake:success", Value::Null).await;
    let t = s.task("lab", None).await;
    for i in 0..600 {
        let body = json!({"body": format!("{i}: {}", "x".repeat(1000))});
        s.api("lab", "POST", &format!("/tasks/{t}/comments"), body).await;
    }
    s.api("lab", "PATCH", &format!("/tasks/{t}"), json!({"assignee_agent_id": a}))
        .await;
    let run = s.wait_run_outcome("lab", &t).await;
    assert_eq!(run["outcome"], "success");
    let recs = fake_records(&s.task_dir("lab", &t));
    assert_eq!(recs.len(), 1);
    let rec = &recs[0];
    let stdin = rec["stdin_bytes"].as_u64().unwrap();
    assert!(stdin > 0 && stdin <= 32 * 1024, "briefing on stdin, capped: {stdin}");
    for (k, v) in rec["env"].as_object().unwrap() {
        assert!(v.as_str().unwrap().len() < 4096, "env {k} too large");
        assert!(
            !k.contains("BRIEF") && !k.contains("WAKE"),
            "context leaked into env {k}"
        );
    }
    for arg in rec["argv"].as_array().unwrap() {
        assert!(arg.as_str().unwrap().len() < 4096, "argv element too large");
    }
}

#[tokio::test]
async fn hang_is_detected_and_human_notified() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "sleeper", "fake:silence", fixed(1)).await;
    let t = s.task("lab", Some(&a)).await;
    let run = s.wait_run_outcome("lab", &t).await;
    assert_eq!(run["outcome"], "timeout_silence");
    let inbox = s.api("lab", "GET", "/inbox", Value::Null).await;
    assert_eq!(inbox[0]["kind"], "run_failed");
    let task = s.api("lab", "GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(task["task"]["status"], "blocked");
}

/// Paperclip: a clean run killed with SIGTERM (exit 143) was counted as `adapter_failed`.
#[tokio::test]
async fn exit_143_after_result_counts_as_success() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "a", "fake:exit143_after_success", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    let run = s.wait_run_outcome("lab", &t).await;
    assert_eq!(
        (run["outcome"].clone(), run["exit_code"].clone()),
        (json!("success"), json!(143))
    );
}

/// Paperclip: "please log in" in a tool's output raised a false `claude_auth_required`.
#[tokio::test]
async fn tool_text_never_triggers_auth() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "a", "fake:login_text_in_tool_output", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    assert_eq!(s.wait_run_outcome("lab", &t).await["outcome"], "success");
    assert_eq!(s.api("lab", "GET", "/inbox", Value::Null).await, json!([]));
}

#[tokio::test]
async fn real_auth_failure_blocks_and_notifies() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "a", "fake:auth_error", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    assert_eq!(s.wait_run_outcome("lab", &t).await["outcome"], "auth_failure");
    assert_eq!(
        s.api("lab", "GET", "/inbox", Value::Null).await[0]["kind"],
        "auth_failure"
    );
}

#[tokio::test]
async fn rate_limit_pauses_other_company_on_same_account() {
    let s = Stack::start(&[("one", "shared"), ("two", "shared"), ("three", "other")], "").await;
    let a = s.agent("one", "a", "fake:rate_limit", Value::Null).await;
    let t = s.task("one", Some(&a)).await;
    assert_eq!(s.wait_run_outcome("one", &t).await["outcome"], "rate_limited");
    let me = &s;
    let health = wait_for("pause reaches company two", || async move {
        let (_, h) = me.front_get("/health").await;
        let paused = |c: &str| {
            h["workers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|w| w["company"] == c)
                .unwrap()["paused_until_ms"]
                .as_i64()
                .unwrap_or(0)
        };
        // The fake's reset time lies in 2100; pauses are capped at 8 days.
        let week = 7 * 24 * 3_600_000;
        (paused("two") > guildhq::db::now_ms() + week).then_some(h)
    })
    .await;
    let three = health["workers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["company"] == "three")
        .unwrap();
    assert_eq!(three["paused_until_ms"], 0, "a different account is unaffected");
    // The run is waiting for the reset, not failed.
    let runs = s.runs("one", &t).await;
    assert_eq!(runs.last().unwrap()["status"], "queued");
    assert_eq!(runs.last().unwrap()["attempt"], 1);
}

/// Paperclip: restarting the server killed the run that requested it. Normally a stop lets runs
/// finish (`drain_secs`); with no drain time a restart interrupts them cleanly and nothing queued
/// is lost.
#[tokio::test]
async fn worker_restart_keeps_queue() {
    let mut s = Stack::start(ONE, "drain_secs = 0\n[limits]\nglobal_tasks = 1\n").await;
    let mut tasks = vec![];
    for i in 0..3 {
        let a = s
            .agent("lab", &format!("a{i}"), "fake:tool_call_long", Value::Null)
            .await;
        tasks.push(s.task("lab", Some(&a)).await);
    }
    tokio::time::sleep(Duration::from_millis(800)).await;
    s.stop_worker("lab");
    s.start_worker("lab");
    for t in &tasks {
        let me = &s;
        let runs = wait_for("task succeeded", || async move {
            let runs = me.runs("lab", t).await;
            runs.iter().any(|r| r["outcome"] == "success").then_some(runs)
        })
        .await;
        for r in runs.iter().filter(|r| r["status"] == "finished") {
            assert!(matches!(r["outcome"].as_str(), Some("success" | "interrupted")), "{r}");
        }
    }
    let all: Vec<Value> = futures_all(&s, &tasks).await;
    assert!(
        all.iter().any(|r| r["outcome"] == "interrupted"),
        "the restart interrupted one run"
    );
}

async fn futures_all(s: &Stack, tasks: &[String]) -> Vec<Value> {
    let mut out = vec![];
    for t in tasks {
        out.extend(s.runs("lab", t).await);
    }
    out
}

#[tokio::test]
async fn garbage_lines_do_not_break_run() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "a", "fake:garbage_lines", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    assert_eq!(s.wait_run_outcome("lab", &t).await["outcome"], "success");
}

#[tokio::test]
async fn second_worker_for_same_company_refuses_to_start() {
    let s = Stack::start(ONE, "").await;
    let out = s.spawn(&["worker", "--company", "lab"]).wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("in use"));
}

/// Paperclip: silent port drift.
#[tokio::test]
async fn second_front_on_busy_port_fails() {
    let s = Stack::start(ONE, "").await;
    let out = s.spawn(&["front"]).wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("busy"));
}

#[tokio::test]
async fn user_stop_interrupts_with_sigint() {
    let s = Stack::start(ONE, "").await;
    let a = s
        .agent(
            "lab",
            "a",
            "fake:sigint_graceful",
            json!({"limits": {"silence_timeout_min": 0, "max_run_min": 0}}),
        )
        .await;
    let t = s.task("lab", Some(&a)).await;
    let (me, tr) = (&s, &t);
    let run_id = wait_for("run running", || async move {
        me.runs("lab", tr)
            .await
            .into_iter()
            .find(|r| r["status"] == "running")
            .map(|r| r["id"].as_str().unwrap().to_owned())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    s.api("lab", "POST", &format!("/runs/{run_id}/stop"), Value::Null).await;
    let run = s.wait_run_outcome("lab", &t).await;
    assert_eq!(
        (run["outcome"].clone(), run["exit_code"].clone()),
        (json!("stopped"), json!(0))
    );
}

/// Real CLI smoke test: `cargo test -p guildhq --test e2e -- --ignored smoke`.
#[tokio::test]
#[ignore = "uses the real claude CLI and its login"]
async fn smoke_real_claude_success() {
    let s = Stack::start(ONE, "").await;
    let which = std::process::Command::new("sh")
        .args(["-c", "command -v claude"])
        .output()
        .unwrap();
    let claude = String::from_utf8(which.stdout).unwrap().trim().to_owned();
    assert!(!claude.is_empty(), "claude CLI not on PATH");
    let cfg = std::fs::read_to_string(&s.config)
        .unwrap()
        .replace(support::fake_bin().to_str().unwrap(), &claude);
    std::fs::write(&s.config, cfg).unwrap();
    // The worker reads claude_bin at start.
    let mut s = s;
    s.stop_worker("lab");
    s.start_worker("lab");
    s.wait_healthy().await;
    let a = s
        .agent(
            "lab",
            "smoke",
            "claude-haiku-5-5",
            json!({"limits": {"silence_timeout_min": 600, "max_run_min": 600}}),
        )
        .await;
    let t = s.task("lab", Some(&a)).await;
    let run = s.wait_run_outcome("lab", &t).await;
    let events = s
        .api(
            "lab",
            "GET",
            &format!("/runs/{}/events", run["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert_eq!(run["outcome"], "success", "{run}\n{events}");
}

/// Paperclip: a timer could not write with an agent key, so a 30-day board key was used.
#[tokio::test]
async fn scoped_service_key_works_through_front() {
    let s = Stack::start(ONE, "").await;
    let key = s
        .api(
            "lab",
            "POST",
            "/service-keys",
            json!({"name": "deck-sync", "scopes": ["tasks:read", "tasks:write"]}),
        )
        .await;
    let token = key["token"].as_str().unwrap().to_owned();
    let stream = tokio::net::TcpStream::connect(("127.0.0.1", s.port)).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = hyper::Request::builder()
        .method("POST")
        .uri("/api/companies/lab/tasks")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(http_body_util::Full::new(hyper::body::Bytes::from(
            r#"{"title":"from the timer"}"#,
        )))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    assert_eq!(resp.status(), 201);
}

#[tokio::test]
async fn unauthenticated_and_non_member_access_is_refused() {
    let s = Stack::start(ONE, "").await;
    let anon = s
        .raw_request("GET", "/api/companies/lab/tasks", Value::Null, None)
        .await
        .unwrap();
    assert_eq!(anon.0, 401);
    let out = std::process::Command::new(support::guildhq_bin())
        .arg("--config")
        .arg(&s.config)
        .args(["admin", "user-add", "eve@example.org", "--name", "Eve"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(b"another long password\n")?;
            c.wait_with_output()
        })
        .unwrap();
    assert!(out.status.success());
    let eve = s.login("eve@example.org", "another long password").await.unwrap();
    let (status, _, list) = s
        .raw_request("GET", "/api/companies", Value::Null, Some(&eve))
        .await
        .unwrap();
    assert_eq!((status, list), (200, json!([])), "Eve belongs to no company");
    let (status, _, _) = s
        .raw_request("GET", "/api/companies/lab/tasks", Value::Null, Some(&eve))
        .await
        .unwrap();
    assert_eq!(status, 403);
}

/// An agent delegates through GuildHQ's MCP tools; the helper is woken on the sub-task.
#[tokio::test]
async fn agent_delegates_through_mcp() {
    let s = Stack::start(ONE, "").await;
    let lead = s.agent("lab", "lead", "fake:delegate", Value::Null).await;
    s.agent("lab", "helper", "fake:success", Value::Null).await;
    let t = s.task("lab", Some(&lead)).await;
    let run = s.wait_run_outcome("lab", &t).await;
    assert_eq!(run["outcome"], "success", "{run}");
    let view = s.api("lab", "GET", &format!("/tasks/{t}"), Value::Null).await;
    let sub = view["children"][0].as_str().expect("a sub-task was created").to_owned();
    assert!(
        view["comments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["body"] == "Delegated to helper.")
    );
    assert_eq!(
        s.wait_run_outcome("lab", &sub).await["outcome"],
        "success",
        "the helper ran"
    );
}

/// Spec §6.9: a question ends the run (no slot held); the answer wakes a fresh run.
#[tokio::test]
async fn question_ends_run_and_answer_wakes_agent() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "asker", "fake:ask_then_finish", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    let run = s.wait_run_outcome("lab", &t).await;
    assert_eq!(run["outcome"], "waiting_human", "{run}");
    let view = s.api("lab", "GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(view["task"]["status"], "blocked");
    assert_eq!(s.api("lab", "GET", "/inbox", Value::Null).await[0]["kind"], "question");
    // The agent will finish next time; then a person answers.
    s.api(
        "lab",
        "PUT",
        &format!("/agents/{a}/agent.md"),
        json!({"agent_md": "---\nname: asker\nmodel: fake:success\n---\nx"}),
    )
    .await;
    s.api(
        "lab",
        "POST",
        &format!("/tasks/{t}/comments"),
        json!({"body": "Use sdb."}),
    )
    .await;
    let me = &s;
    let tr = &t;
    wait_for("second run succeeds", || async move {
        me.runs("lab", tr)
            .await
            .iter()
            .any(|r| r["outcome"] == "success")
            .then_some(())
    })
    .await;
}

/// Spec §7: an action that needs a person waits in the inbox; once allowed, the next run passes.
#[tokio::test]
async fn approval_waits_for_a_person_then_passes() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "ops", "fake:approval_then_finish", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    let run = s.wait_run_outcome("lab", &t).await;
    assert_eq!(run["outcome"], "waiting_human", "{run}");
    let approvals = s.api("lab", "GET", "/approvals", Value::Null).await;
    assert_eq!(approvals[0]["input"]["command"], "systemctl restart jellyfin");
    let id = approvals[0]["id"].as_str().unwrap().to_owned();
    s.api(
        "lab",
        "POST",
        &format!("/approvals/{id}/decide"),
        json!({"allow": true}),
    )
    .await;
    let me = &s;
    let tr = &t;
    wait_for("run after approval succeeds", || async move {
        me.runs("lab", tr)
            .await
            .iter()
            .any(|r| r["outcome"] == "success")
            .then_some(())
    })
    .await;
}

/// A routine fires through its webhook on the front, with no session, only its token.
#[tokio::test]
async fn routine_webhook_through_front() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "heimdall", "fake:success", Value::Null).await;
    let r = s
        .api(
            "lab",
            "POST",
            "/routines",
            json!({"name": "check", "task_title": "Check the media server", "assignee_agent_id": a}),
        )
        .await;
    let id = r["id"].as_str().unwrap().to_owned();
    let hook = s
        .api("lab", "POST", &format!("/routines/{id}/webhook"), Value::Null)
        .await;
    let (path, token) = (
        hook["url_path"].as_str().unwrap().to_owned(),
        hook["token"].as_str().unwrap().to_owned(),
    );
    let call = |tok: String| {
        let (port, path) = (s.port, path.clone());
        async move {
            let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let (mut sender, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
                .await
                .unwrap();
            tokio::spawn(conn);
            let req = hyper::Request::builder()
                .method("POST")
                .uri(path)
                .header("host", "localhost")
                .header("x-guildhq-token", tok)
                .body(http_body_util::Full::new(hyper::body::Bytes::new()))
                .unwrap();
            sender.send_request(req).await.unwrap().status().as_u16()
        }
    };
    assert_eq!(call("wrong".into()).await, 401);
    assert_eq!(call(token).await, 200);
    let tasks = s.api("lab", "GET", "/tasks", Value::Null).await;
    let t = tasks[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(s.wait_run_outcome("lab", &t).await["outcome"], "success");
}
