//! One test per Paperclip failure mode (spec §18), named after the row it guards against. Most
//! run real front and worker processes against the fake claude CLI; rows about stored data or
//! library rules call the library directly.

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::{Stack, fake_records, terminate, wait_for};

const ONE: &[(&str, &str)] = &[("lab", "acc")];

/// `spawn E2BIG`: the whole comment history went into one environment variable, retried forever.
#[tokio::test]
async fn e2big_briefing_goes_by_stdin_and_stays_small() {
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

/// E2BIG, second half: a failing run is not retried endlessly; past its policy a person hears of it.
#[tokio::test]
async fn e2big_failures_are_retried_with_a_cap() {
    let s = Stack::start(ONE, "").await;
    let retry = json!({"retry": {"mode": "fixed", "attempts": 1}});
    let a = s.agent("lab", "crasher", "fake:crash", retry).await;
    let t = s.task("lab", Some(&a)).await;
    let me = &s;
    let t2 = t.as_str();
    wait_for("the task is blocked", || async move {
        let task = me.api("lab", "GET", &format!("/tasks/{t2}"), Value::Null).await;
        (task["task"]["status"] == "blocked").then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(s.runs("lab", &t).await.len(), 1, "no retry past the policy");
    assert_eq!(
        s.api("lab", "GET", "/inbox", Value::Null).await[0]["kind"],
        "run_failed"
    );
}

/// Session resume was broken in CLI mode: runs start fresh unless an agent opts in.
#[tokio::test]
async fn session_resume_is_off_by_default() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "worker", "fake:success", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    s.wait_run_outcome("lab", &t).await;
    s.api(
        "lab",
        "POST",
        &format!("/tasks/{t}/comments"),
        json!({"body": "one more thing"}),
    )
    .await;
    let me = &s;
    let t2 = t.as_str();
    wait_for("a second finished run", || async move {
        let runs = me.runs("lab", t2).await;
        (runs.iter().filter(|r| r["status"] == "finished").count() >= 2).then_some(())
    })
    .await;
    for rec in fake_records(&s.task_dir("lab", &t)) {
        assert!(
            !rec["argv"].as_array().unwrap().iter().any(|a| a == "--resume"),
            "a fresh run with a briefing, never --resume by default"
        );
    }
}

/// A clean run got SIGTERM (exit 143) and counted as `adapter_failed`.
#[tokio::test]
async fn exit_143_after_a_result_is_a_success() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "a", "fake:exit143_after_success", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    let run = s.wait_run_outcome("lab", &t).await;
    assert_eq!(
        (run["outcome"].clone(), run["exit_code"].clone()),
        (json!("success"), json!(143))
    );
}

/// "Please log in" in a tool's output raised a false `claude_auth_required`.
#[tokio::test]
async fn login_text_in_tool_output_is_not_an_auth_failure() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "a", "fake:login_text_in_tool_output", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    assert_eq!(s.wait_run_outcome("lab", &t).await["outcome"], "success");
    assert_eq!(s.api("lab", "GET", "/inbox", Value::Null).await, json!([]));
}

/// A service stop hit its timeout and left Postgres' `postmaster.pid` behind: a stopped worker
/// leaves nothing that stops the next start.
#[tokio::test]
async fn a_stopped_worker_starts_again_cleanly() {
    let mut s = Stack::start(ONE, "").await;
    for _ in 0..3 {
        s.stop_worker("lab");
        s.start_worker("lab");
        s.wait_healthy().await;
    }
}

/// Tasks without a project got an empty home: every task gets a folder with `results/`.
#[tokio::test]
async fn a_task_without_a_project_gets_a_folder() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "a", "fake:success", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    s.wait_run_outcome("lab", &t).await;
    assert!(s.task_dir("lab", &t).join("results").is_dir());
}

/// A switch of the auth mode left an empty inbox: a local user linked to LDAP keeps its id.
#[test]
fn a_local_user_linked_to_ldap_keeps_its_id() {
    let c = hyperhq::db::open_memory(hyperhq::db::INSTANCE_MIGRATIONS).unwrap();
    let local = hyperhq::auth::add_user(&c, "ada", "ada@example.org", "Ada", "a long password", false).unwrap();
    let du = |id: &str| hyperhq::ldap::DirUser {
        id: id.into(),
        uid: "ada".into(),
        email: "ada@example.org".into(),
        name: "Ada".into(),
        groups: vec![],
    };
    let other = hyperhq::auth::directory_user(&c, &du("u-other"), None)
        .unwrap()
        .unwrap();
    assert_ne!(other.id, local.id, "not before an admin links it");
    c.execute("UPDATE users SET directory=1 WHERE id=?1", [&local.id])
        .unwrap();
    let u = hyperhq::auth::directory_user(&c, &du("u-3"), None).unwrap().unwrap();
    assert_eq!(u.id, local.id);
}

/// Silent port drift: a busy port is an error, never a quiet move to another one.
#[tokio::test]
async fn a_busy_port_fails_instead_of_drifting() {
    let s = Stack::start(ONE, "").await;
    let out = s.spawn(&["front"]).wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("busy"));
}

/// Two instances' cookies collided: one instance (one login) serves every company.
#[tokio::test]
async fn one_login_serves_every_company() {
    let s = Stack::start(&[("lab", "acc"), ("home", "acc")], "").await;
    for company in ["lab", "home"] {
        let (status, _) = s.front_get(&format!("/api/companies/{company}/tasks")).await;
        assert_eq!(status, 200, "{company}");
    }
    let (_, list) = s.front_get("/api/companies").await;
    assert_eq!(list.as_array().unwrap().len(), 2);
}

/// A company import failed (422) on unpinned skills: templates are pinned to a full commit.
#[test]
fn templates_are_pinned_to_a_commit() {
    use hyperhq::worker::templates::is_commit;
    assert!(!is_commit("main"));
    assert!(!is_commit("v1.2"));
    assert!(is_commit("0123456789abcdef0123456789abcdef01234567"));
}

/// A setup-token reaper logged 5,760 errors a day: a failing periodic job logs rarely.
#[tokio::test]
async fn a_failing_periodic_job_does_not_flood_the_log() {
    let s = Stack::start(ONE, "").await;
    // A worker for a company the front does not know: its account lookup fails every second.
    let mut w = s.spawn(&["worker", "--company", "ghost"]);
    tokio::time::sleep(Duration::from_secs(5)).await;
    terminate(&mut w);
    let out = w.wait_with_output().unwrap();
    let log = String::from_utf8_lossy(&out.stderr);
    let lines = log.matches("front not answering").count();
    assert_eq!(lines, 1, "logged once, not every second:\n{log}");
}

/// Only the routine's owner could change its triggers: rights come from roles.
#[tokio::test]
async fn routines_are_changed_by_role_not_by_owner() {
    let s = Stack::start(ONE, "").await;
    let r = s
        .api(
            "lab",
            "POST",
            "/routines",
            json!({"name": "weekly", "cron": "0 9 * * 1", "task_title": "Report"}),
        )
        .await;
    let rid = r["id"].as_str().unwrap().to_owned();
    let (status, u) = s
        .front_request(
            "POST",
            "/api/users",
            json!({"username": "bea", "email": "bea@example.org", "name": "Bea", "password": "another long password"}),
        )
        .await;
    assert_eq!(status, 201, "{u}");
    let bea = u["user"]["id"].as_str().unwrap();
    s.api(
        "lab",
        "PUT",
        &format!("/members/{bea}"),
        json!({"name": "Bea", "role": "admin"}),
    )
    .await;
    let cookie = s.login("bea", "another long password").await.unwrap();
    let (status, _, body) = s
        .raw_request(
            "PATCH",
            &format!("/api/companies/lab/routines/{rid}"),
            json!({"cron": "0 10 * * 1"}),
            Some(&cookie),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "another admin may change it: {body}");
}

/// A timer could not write with an agent key, so a 30-day board key was used: scoped keys.
#[tokio::test]
async fn a_scoped_service_key_writes_from_a_timer() {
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

/// Agents could change their own adapter config: widening one's own rights is never applied.
#[test]
fn agents_cannot_widen_their_own_rights() {
    use hyperhq::worker::agents::{grants_beyond, parse};
    let me = parse("---\nname: a\nmodel: m\npermissions: {may_edit_agents: true}\n---\n")
        .unwrap()
        .front;
    let wider = parse("---\nname: a\nmodel: m\npermissions: {may_edit_agents: true, may_merge: true}\n---\n")
        .unwrap()
        .front;
    assert!(grants_beyond(&me, Some(&me), &wider));
    assert!(!grants_beyond(&me, Some(&me), &me));
}

/// Only the last assistant message was posted: the report goes to the thread and the full
/// protocol is kept.
#[tokio::test]
async fn the_report_and_the_full_protocol_are_kept() {
    let s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "worker", "fake:success", Value::Null).await;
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
    assert!(events.as_array().unwrap().len() >= 3, "every stream line is stored");
    let task = s.api("lab", "GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(task["comments"].as_array().unwrap().last().unwrap()["body"], "Done.");
}

/// There was no uptime monitor: `/health` answers 503 when a worker is gone and reports the
/// scheduler's progress when it is there.
#[tokio::test]
async fn health_shows_a_missing_worker_and_scheduler_progress() {
    let mut s = Stack::start(ONE, "").await;
    let (status, h) = s.front_get("/health").await;
    assert_eq!(status, 200, "{h}");
    assert!(h["workers"][0]["tick_age_ms"].as_i64().unwrap() < 5_000);
    let me = &s;
    wait_for("a snapshot age in /health", || async move {
        let (_, h) = me.front_get("/health").await;
        h["workers"][0]["snapshot_age_ms"].as_i64().filter(|a| *a < 60_000)
    })
    .await;
    s.stop_worker("lab");
    let (status, h) = s.front_get("/health").await;
    assert_eq!((status, h["workers"][0]["reachable"].clone()), (503, json!(false)));
}

/// A server restart killed the run that asked for it: a stop lets running runs finish.
#[tokio::test]
async fn a_restart_lets_the_running_run_finish() {
    let mut s = Stack::start(ONE, "").await;
    let a = s.agent("lab", "a", "fake:tool_call_long", Value::Null).await;
    let t = s.task("lab", Some(&a)).await;
    let me = &s;
    let t2 = t.as_str();
    wait_for("the run is running", || async move {
        me.runs("lab", t2)
            .await
            .iter()
            .any(|r| r["status"] == "running")
            .then_some(())
    })
    .await;
    s.stop_worker("lab");
    s.start_worker("lab");
    let run = s.wait_run_outcome("lab", &t).await;
    assert_eq!(run["outcome"], "success", "drained, not interrupted");
}
