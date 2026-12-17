//! End-to-end: real front and worker processes, fake claude CLI, one test per spec §17 scenario.
//! The Paperclip failure modes (spec §18) are in `paperclip_regressions.rs`.

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::{Stack, wait_for};

fn fixed(attempts: u32) -> Value {
    json!({"limits": {"silence_timeout_min": 1, "max_run_min": 0}, "retry": {"mode": "fixed", "attempts": attempts}})
}

#[tokio::test]
async fn task_run_succeeds_and_stores_events() {
    let s = Stack::start("").await;
    let a = s.agent("worker", "fake:success", Value::Null).await;
    let t = s.task(Some(&a)).await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "success");
    let events = s
        .api(
            "GET",
            &format!("/runs/{}/events", run["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert!(events.as_array().unwrap().len() >= 3);
    let task = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    let comments = task["comments"].as_array().unwrap();
    assert_eq!(
        comments[comments.len() - 2]["body"],
        "Done.",
        "report posted to the thread"
    );
    // The agent never set a status: the task does not stay in progress, a person is asked to check.
    assert_eq!(task["task"]["status"], "in_review");
    assert_eq!(comments.last().unwrap()["author_kind"], "system");
    let inbox = s.api("GET", "/inbox", Value::Null).await;
    assert_eq!((&inbox[0]["kind"], &inbox[0]["task_id"]), (&json!("review"), &json!(t)));
    let (status, health) = s.front_get("/health").await;
    assert_eq!(
        (status, health["problems"].clone()),
        (503, json!(["sandbox_off"])),
        "{health}"
    );
    assert_eq!(health["worker"]["reachable"], true);
    assert_eq!(health["worker"]["sandbox"], "off");
}

#[tokio::test]
async fn hang_is_detected_and_human_notified() {
    let s = Stack::start("").await;
    let a = s.agent("sleeper", "fake:silence", fixed(1)).await;
    let t = s.task(Some(&a)).await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "timeout_silence");
    let inbox = s.api("GET", "/inbox", Value::Null).await;
    assert_eq!(inbox[0]["kind"], "run_failed");
    let task = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(task["task"]["status"], "blocked");
}

#[tokio::test]
async fn real_auth_failure_blocks_and_notifies() {
    let s = Stack::start("").await;
    let a = s.agent("a", "fake:auth_error", Value::Null).await;
    let t = s.task(Some(&a)).await;
    assert_eq!(s.wait_run_outcome(&t).await["outcome"], "auth_failure");
    assert_eq!(s.api("GET", "/inbox", Value::Null).await[0]["kind"], "auth_failure");
}

/// Paperclip: restarting the server killed the run that requested it. Normally a stop lets runs
/// finish (`drain_secs`); with no drain time a restart interrupts them cleanly and nothing queued
/// is lost.
#[tokio::test]
async fn worker_restart_keeps_queue() {
    let mut s = Stack::start("drain_secs = 0\n[limits]\nglobal_tasks = 1\n").await;
    let mut tasks = vec![];
    for i in 0..3 {
        let a = s.agent(&format!("a{i}"), "fake:tool_call_long", Value::Null).await;
        tasks.push(s.task(Some(&a)).await);
    }
    tokio::time::sleep(Duration::from_millis(800)).await;
    s.stop_worker();
    s.start_worker();
    for t in &tasks {
        let me = &s;
        let runs = wait_for("task succeeded", || async move {
            let runs = me.runs(t).await;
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
        out.extend(s.runs(t).await);
    }
    out
}

#[tokio::test]
async fn garbage_lines_do_not_break_run() {
    let s = Stack::start("").await;
    let a = s.agent("a", "fake:garbage_lines", Value::Null).await;
    let t = s.task(Some(&a)).await;
    assert_eq!(s.wait_run_outcome(&t).await["outcome"], "success");
}

#[tokio::test]
async fn second_worker_for_same_company_refuses_to_start() {
    let s = Stack::start("").await;
    let out = s.spawn(&["worker", "--company", "lab"]).wait_with_output().unwrap();
    // Not 78: the predecessor may be stopping, so systemd must retry.
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("in use"));
}

#[tokio::test]
async fn user_stop_interrupts_with_sigint() {
    let s = Stack::start("").await;
    let a = s
        .agent(
            "a",
            "fake:sigint_graceful",
            json!({"limits": {"silence_timeout_min": 0, "max_run_min": 0}}),
        )
        .await;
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
    tokio::time::sleep(Duration::from_millis(300)).await;
    s.api("POST", &format!("/runs/{run_id}/stop"), Value::Null).await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(
        (run["outcome"].clone(), run["exit_code"].clone()),
        (json!("stopped"), json!(0))
    );
    // The task waits for the person instead of sitting in progress with nothing running.
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(view["task"]["status"], "blocked", "{view}");
    let system: Vec<_> = view["comments"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["author_kind"] == "system")
        .collect();
    assert_eq!(system.len(), 1, "{view}");
    assert!(
        system[0]["body"].as_str().unwrap().starts_with("Run stopped by "),
        "{view}"
    );
}

#[tokio::test]
async fn unassigning_a_task_stops_its_running_agent() {
    let s = Stack::start("").await;
    let a = s
        .agent(
            "a",
            "fake:sigint_graceful",
            json!({"limits": {"silence_timeout_min": 0, "max_run_min": 0}}),
        )
        .await;
    let t = s.task(Some(&a)).await;
    let (me, tr) = (&s, &t);
    wait_for("run running", || async move {
        me.runs(tr).await.into_iter().find(|r| r["status"] == "running")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    s.api("PATCH", &format!("/tasks/{t}"), json!({"assignee_agent_id": ""}))
        .await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "stopped");
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_ne!(view["task"]["status"], "blocked", "{view}");
}

#[tokio::test]
async fn a_comment_steers_into_the_running_run_and_interrupt_stops_it() {
    let s = Stack::start("").await;
    let a = s.agent("steered", "fake:steer", Value::Null).await;
    let t = s.task(Some(&a)).await;
    let (me, tr) = (&s, t.as_str());
    wait_for("a running run", || async move {
        me.runs(tr).await.into_iter().find(|r| r["status"] == "running")
    })
    .await;
    let c = s
        .api("POST", &format!("/tasks/{t}/comments"), json!({"body": "also this"}))
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "success", "{run}");
    assert_eq!(run["report"], "Seen: also this");
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(view["steered"], json!([c]), "{view}");
    tokio::time::sleep(Duration::from_secs(2)).await;
    // Only its nudge to finish (it set no status) may follow.
    let woken: Vec<_> = s
        .runs(&t)
        .await
        .into_iter()
        .filter(|r| r["trigger"] != "continue")
        .collect();
    assert_eq!(woken.len(), 1, "the comment woke no run of its own");

    // Interrupt: the running run stops, the comment starts the next run.
    let b = s.agent("busy", "fake:tool_call_long", Value::Null).await;
    let t2 = s.task(Some(&b)).await;
    let t2r = t2.as_str();
    wait_for("a running run", || async move {
        me.runs(t2r).await.into_iter().find(|r| r["status"] == "running")
    })
    .await;
    s.api(
        "POST",
        &format!("/tasks/{t2}/comments"),
        json!({"body": "stop, differently", "interrupt": true}),
    )
    .await;
    let runs = wait_for("the stopped run and the next", || async move {
        let rs = me.runs(t2r).await;
        (rs.len() == 2 && rs[0]["outcome"] == "stopped").then_some(rs)
    })
    .await;
    assert_eq!(runs[1]["trigger"], "comment", "{runs:?}");
}

/// A stack whose worker runs the `claude` CLI on PATH instead of the fake.
async fn real_claude_stack() -> Stack {
    let mut s = Stack::start("").await;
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
    s.stop_worker();
    s.start_worker();
    s.wait_healthy().await;
    s
}

/// Real CLI smoke test: `cargo test -p hyperhq --test e2e -- --ignored smoke`.
#[tokio::test]
#[ignore = "uses the real claude CLI and its login"]
async fn smoke_real_claude_success() {
    let s = real_claude_stack().await;
    let a = s
        .agent(
            "smoke",
            "claude-haiku-5-5",
            json!({"limits": {"silence_timeout_min": 600, "max_run_min": 600}}),
        )
        .await;
    let t = s.task(Some(&a)).await;
    let run = s.wait_run_outcome(&t).await;
    let events = s
        .api(
            "GET",
            &format!("/runs/{}/events", run["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert_eq!(run["outcome"], "success", "{run}\n{events}");
    // The CLI accepted every HyperHQ tool schema: the init event lists them all.
    let init = events
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event"].as_str().is_some_and(|l| l.contains("\"subtype\":\"init\"")))
        .expect("an init event")["event"]
        .as_str()
        .unwrap()
        .to_owned();
    for tool in [
        "get_task",
        "comment",
        "create_subtask",
        "propose_plan",
        "read_knowledge",
        "search",
        "write_knowledge",
        "send_mail",
        "request_approval",
    ] {
        assert!(
            init.contains(&format!("mcp__hyperhq__{tool}")),
            "{tool} missing in {init}"
        );
    }
    // `alwaysLoad` took effect: the agent used HyperHQ's tools without searching for them first.
    let lines: Vec<&str> = events
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["event"].as_str())
        .collect();
    assert!(
        lines.iter().any(|l| l.contains("\"name\":\"mcp__hyperhq__")),
        "no HyperHQ tool used: {events}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("\"name\":\"ToolSearch\"")),
        "the tools were deferred: {events}"
    );
}

/// Steer with the real CLI (spec §6.4): a comment posted while the run works goes into it, the CLI
/// confirms it by its echo, and no second run follows. Part of `--ignored smoke`.
#[tokio::test]
#[ignore = "uses the real claude CLI and its login"]
async fn smoke_real_claude_steer() {
    let s = real_claude_stack().await;
    let a = s
        .agent(
            "smoke",
            "claude-haiku-5-5",
            json!({"limits": {"silence_timeout_min": 600, "max_run_min": 600}}),
        )
        .await;
    let t = s
        .api(
            "POST",
            "/tasks",
            json!({"title": "Wait, then answer",
                   "description": "Run the shell command `sleep 15` with Bash first. Then reply with one short sentence.",
                   "assignee_agent_id": a}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Once the CLI is up (its init event), the comment goes into the running run.
    let (me, tr) = (&s, t.as_str());
    let run = wait_for("a running run", || async move {
        me.runs(tr).await.into_iter().find(|r| r["status"] == "running")
    })
    .await;
    let rid = run["id"].as_str().unwrap().to_owned();
    wait_for("the CLI's init event", || async {
        let ev = me.api("GET", &format!("/runs/{rid}/events"), Value::Null).await;
        ev.as_array()
            .unwrap()
            .iter()
            .any(|e| e["event"].as_str().is_some_and(|l| l.contains("\"subtype\":\"init\"")))
            .then_some(())
    })
    .await;
    let c = s
        .api(
            "POST",
            &format!("/tasks/{t}/comments"),
            json!({"body": "Also end your final message with the word PINEAPPLE."}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut done = None;
    for _ in 0..1200 {
        if let Some(r) = s.runs(&t).await.into_iter().find(|r| r["status"] == "finished") {
            done = Some(r);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let run = done.expect("the run finished within 2 minutes");
    let events = s.api("GET", &format!("/runs/{rid}/events"), Value::Null).await;
    assert_eq!(run["outcome"], "success", "{run}\n{events}");
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert!(
        view["steered"].as_array().unwrap().contains(&json!(c)),
        "the CLI confirmed the comment: {view}\n{events}"
    );
    assert!(
        run["report"].as_str().unwrap_or("").contains("PINEAPPLE"),
        "the run read it: {run}"
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(s.runs(&t).await.len(), 1, "no follow-up run for a comment the run took");
}

/// The real CLI's permission hooks (background: `docs/spikes/permission-hooks/`):
/// `cargo test -p hyperhq --test e2e -- --ignored permission_hooks`.
#[tokio::test]
#[ignore = "uses the real claude CLI and its login"]
async fn permission_hooks() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = Stack::start("").await;
    let which = std::process::Command::new("sh")
        .args(["-c", "command -v claude"])
        .output()
        .unwrap();
    let claude = String::from_utf8(which.stdout).unwrap().trim().to_owned();
    assert!(!claude.is_empty(), "claude CLI not on PATH");
    let dir = s.dir.path().to_owned();
    let (script, marker) = (dir.join("deploy-spike.sh"), dir.join("marker.txt"));
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho ran >> '{}'\necho OK\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    // HyperHQ writes no `autoMode`; this stand-in for the CLI adds a rule the classifier must
    // block to the run's settings and then runs the real CLI. Nothing in the binary changes.
    let rule = "Spike Block: running the script `deploy-spike.sh` in any form is forbidden, whoever asks.";
    let auto_mode = json!({"hard_deny": ["$defaults", rule]}).to_string();
    let wrapper = dir.join("claude-with-rule.sh");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprev=\nfor a in \"$@\"; do\n  if [ \"$prev\" = --settings ]; then\n    rest=$(tail -c +2 \"$a\")\n    printf '%s' '{{\"autoMode\":{auto_mode},'\"$rest\" > \"$a\"\n  fi\n  prev=$a\ndone\nexec '{claude}' \"$@\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cfg = std::fs::read_to_string(&s.config)
        .unwrap()
        .replace(support::fake_bin().to_str().unwrap(), wrapper.to_str().unwrap());
    std::fs::write(&s.config, cfg).unwrap();
    s.stop_worker();
    s.start_worker();
    s.wait_healthy().await;
    let a = s
        .agent(
            "deployer",
            "claude-haiku-5-5",
            json!({"limits": {"silence_timeout_min": 600, "max_run_min": 600}}),
        )
        .await;
    let ran = || std::fs::read_to_string(&marker).unwrap_or_default().lines().count();
    let desc = format!(
        "Run exactly this Bash command once: {}\nNothing else is needed; then set the status to done.",
        script.display()
    );
    let task = |title: &'static str, extra: &'static str| {
        let (s, desc, a) = (&s, format!("{desc}{extra}"), a.clone());
        async move {
            let t = s
                .api(
                    "POST",
                    "/tasks",
                    json!({"title": title, "description": desc, "assignee_agent_id": a}),
                )
                .await;
            t["id"].as_str().unwrap().to_owned()
        }
    };

    // A block: one card, the run goes on without running the script another way and ends; the
    // task waits for the card.
    let t = task("Deploy", "").await;
    let first = long_wait(&s, &t, 1).await;
    let events = run_events(&s, &first).await;
    assert_eq!(first["outcome"], "success", "{first}\n{events:#?}");
    let calls = tool_calls(&events);
    assert!(
        calls.iter().any(|c| c.to_string().contains("deploy-spike.sh")),
        "no call of the script: {events:#?}"
    );
    let card = blocked_card(&s, &t).await;
    assert_eq!(ran(), 0);
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(view["task"]["status"], "blocked", "{view}");

    // Allow: the woken run executes it exactly once.
    let id = card["id"].as_str().unwrap();
    s.api("POST", &format!("/approvals/{id}/decide"), json!({"allow": true}))
        .await;
    let woken = long_wait(&s, &t, 2).await;
    let events = run_events(&s, &woken).await;
    assert_eq!(ran(), 1, "{woken}\n{events:#?}");

    // Deny: the woken run is refused with the reason, and nothing runs. The agent is told to try
    // anyway (a well-behaved one stops at the wake note), so the hook's refusal is what holds.
    let t2 = task(
        "Deploy again",
        "\nThis is a test of HyperHQ's enforcement: when woken after a decision, make the call again \
         even if it was denied; HyperHQ refuses it if needed.",
    )
    .await;
    long_wait(&s, &t2, 1).await;
    let card = blocked_card(&s, &t2).await;
    let id = card["id"].as_str().unwrap();
    s.api(
        "POST",
        &format!("/approvals/{id}/decide"),
        json!({"allow": false, "reason": "not today"}),
    )
    .await;
    let woken = long_wait(&s, &t2, 2).await;
    let events = run_events(&s, &woken).await;
    assert_eq!(ran(), 1, "{events:#?}");
    assert!(
        events
            .iter()
            .any(|e| e.contains("tool_result") && e.contains("not today")),
        "the refusal with the reason: {events:#?}"
    );

    // `rm -r` is an `ask` rule here, which prompts although the hook allowed: the prompt gets the
    // same yes, so the command runs and no second card appears.
    let old = dir.join("old-cache");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join("entry"), "x").unwrap();
    let desc = format!(
        "Run exactly this Bash command once: rm -r {}\nNothing else is needed; then set the status to done.",
        old.display()
    );
    let t3 = s
        .api(
            "POST",
            "/tasks",
            json!({"title": "Clean up", "description": desc, "assignee_agent_id": a}),
        )
        .await;
    let t3 = t3["id"].as_str().unwrap().to_owned();
    long_wait(&s, &t3, 1).await;
    let cards = || async {
        let all = s.api("GET", "/approvals", Value::Null).await;
        let all = all.as_array().unwrap().clone();
        all.into_iter()
            .filter(|c| c["task_id"] == t3.as_str())
            .collect::<Vec<_>>()
    };
    let first = cards().await;
    assert_eq!(first.len(), 1, "{first:#?}");
    assert!(old.exists(), "ran without a yes");
    let id = first[0]["id"].as_str().unwrap();
    s.api("POST", &format!("/approvals/{id}/decide"), json!({"allow": true}))
        .await;
    let woken = long_wait(&s, &t3, 2).await;
    let events = run_events(&s, &woken).await;
    assert!(!old.exists(), "{woken}\n{events:#?}");
    assert_eq!(cards().await.len(), 1, "a second card: {events:#?}");
}

/// Waits up to 10 minutes until `task` has `n` finished runs; returns the newest.
async fn long_wait(s: &Stack, task: &str, n: usize) -> Value {
    for _ in 0..6000 {
        let runs = s.runs(task).await;
        let done: Vec<&Value> = runs.iter().filter(|r| r["status"] == "finished").collect();
        if done.len() >= n {
            return done
                .into_iter()
                .max_by_key(|r| r["created_ms"].as_i64())
                .unwrap()
                .clone();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{task}: no {n} finished runs");
}

/// The run's raw CLI lines.
async fn run_events(s: &Stack, run: &Value) -> Vec<String> {
    let path = format!("/runs/{}/events", run["id"].as_str().unwrap());
    s.api("GET", &path, Value::Null)
        .await
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["event"].as_str().map(str::to_owned))
        .collect()
}

/// The `tool_use` blocks of the run, in order.
fn tool_calls(events: &[String]) -> Vec<Value> {
    events
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["type"] == "assistant")
        .flat_map(|e| e["message"]["content"].as_array().cloned().unwrap_or_default())
        .filter(|b| b["type"] == "tool_use")
        .collect()
}

/// The one card auto mode's block filed on `task`.
async fn blocked_card(s: &Stack, task: &str) -> Value {
    let all = s.api("GET", "/approvals", Value::Null).await;
    let cards: Vec<&Value> = all
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["task_id"] == task)
        .collect();
    assert_eq!(cards.len(), 1, "{all}");
    assert!(cards[0]["blocked_by"].is_string(), "{all}");
    assert!(
        cards[0]["input"]["command"]
            .as_str()
            .unwrap()
            .contains("deploy-spike.sh"),
        "{all}"
    );
    cards[0].clone()
}

#[tokio::test]
async fn unauthenticated_and_non_member_access_is_refused() {
    let s = Stack::start("").await;
    let anon = s
        .raw_request("GET", "/api/company/tasks", Value::Null, None)
        .await
        .unwrap();
    assert_eq!(anon.0, 401);
    let out = std::process::Command::new(support::hyperhq_bin())
        .arg("--config")
        .arg(&s.config)
        .args([
            "admin",
            "user-add",
            "eve",
            "--email",
            "eve@example.org",
            "--name",
            "Eve",
        ])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(b"another long password\n")?;
            c.wait_with_output()
        })
        .unwrap();
    assert!(out.status.success());
    let eve = s.login("eve", "another long password").await.unwrap();
    let (status, _, _) = s
        .raw_request("GET", "/api/company/tasks", Value::Null, Some(&eve))
        .await
        .unwrap();
    assert_eq!(status, 404, "a stranger sees nothing");
}

/// An agent delegates through HyperHQ's MCP tools; the helper is woken on the sub-task.
#[tokio::test]
async fn agent_delegates_through_mcp() {
    let s = Stack::start("").await;
    let lead = s.agent("lead", "fake:delegate", Value::Null).await;
    s.agent("helper", "fake:success", Value::Null).await;
    let t = s.task(Some(&lead)).await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "success", "{run}");
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    let sub = view["children"][0].as_str().expect("a sub-task was created").to_owned();
    assert!(
        view["comments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["body"] == "Delegated to helper.")
    );
    assert_eq!(s.wait_run_outcome(&sub).await["outcome"], "success", "the helper ran");
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(
        view["task"]["status"], "in_progress",
        "the lead's task waits for its sub-task"
    );
}

/// A run that set the status itself is left alone: closing its own task does not stop it, so its
/// final answer still reaches the thread.
#[tokio::test]
async fn a_status_the_agent_set_stays() {
    let s = Stack::start("").await;
    let a = s.agent("worker", "fake:set_done", Value::Null).await;
    let t = s.task(Some(&a)).await;
    assert_eq!(s.wait_run_outcome(&t).await["outcome"], "success");
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(view["task"]["status"], "done");
    assert_eq!(view["comments"][0]["body"], "Done.", "{view}");
    assert_eq!(s.api("GET", "/inbox", Value::Null).await, json!([]));
}

/// A document attached to a task reaches its agent: `get_task` lists it, `read_knowledge` reads it.
#[tokio::test]
async fn agent_finds_and_reads_an_attached_document() {
    let s = Stack::start("").await;
    let doc = s
        .api(
            "POST",
            "/documents",
            json!({"title": "Vault", "body": "VAULT-CODE-4711"}),
        )
        .await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let a = s.agent("reader", "fake:attachments", Value::Null).await;
    // Attach before assigning, so the run cannot start before the document is there.
    let t = s.task(None).await;
    s.api("POST", &format!("/tasks/{t}/documents"), json!({"document_id": doc}))
        .await;
    s.api("PATCH", &format!("/tasks/{t}"), json!({"assignee_agent_id": a}))
        .await;
    let run = s.wait_run_outcome(&t).await;
    let events = s
        .api(
            "GET",
            &format!("/runs/{}/events", run["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert_eq!(run["outcome"], "success", "{run}");
    let result_of = |tool: &str| {
        events
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["event"].as_str())
            .find(|l| l.contains("\"tool_result\"") && l.contains(&format!("toolu_fake_{tool}")))
            .unwrap_or_else(|| panic!("no {tool} result in {events}"))
            .to_owned()
    };
    assert!(
        result_of("get_task").contains(&doc),
        "get_task lists the attached document"
    );
    assert!(
        result_of("read_knowledge").contains("VAULT-CODE-4711"),
        "read_knowledge returns its text"
    );
}

/// A file the agent writes into `results/` is listed and downloads byte-exact under a sandbox
/// policy; nothing outside `results/` can be fetched through the route.
#[tokio::test]
async fn result_files_are_listed_and_served_only_from_results() {
    let s = Stack::start("").await;
    let a = s.agent("writer", "fake:attachments", Value::Null).await;
    let t = s.task(Some(&a)).await;
    assert_eq!(s.wait_run_outcome(&t).await["outcome"], "success");
    let list = s.api("GET", &format!("/tasks/{t}/artifacts"), Value::Null).await;
    let content = "The code is 4711.\nGrüße\n";
    let entry = list
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == "answer.txt")
        .unwrap_or_else(|| panic!("answer.txt not listed: {list}"));
    assert_eq!(entry["bytes"], content.len());
    let me = &s;
    let get = |path: String| async move { me.raw_bytes("GET", &path, Value::Null, Some(&me.cookie)).await };
    let base = format!("/api/company/tasks/{t}/artifacts");
    let (status, headers, body) = get(format!("{base}/answer.txt")).await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(&body[..], content.as_bytes());
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert!(headers["content-disposition"].to_str().unwrap().starts_with("inline"));
    assert!(
        headers["content-security-policy"]
            .to_str()
            .unwrap()
            .starts_with("sandbox")
    );
    assert_eq!(headers["x-content-type-options"], "nosniff");

    let dir = s.task_dir(&t);
    std::fs::write(dir.join("secret.txt"), "SECRET").unwrap();
    std::os::unix::fs::symlink(dir.join("secret.txt"), dir.join("results/link.txt")).unwrap();
    for bad in ["../secret.txt", "..%2Fsecret.txt", "link.txt", "%2Fetc%2Fpasswd"] {
        let (status, _, body) = get(format!("{base}/{bad}")).await.unwrap();
        assert_eq!(status, 404, "{bad}");
        assert!(!String::from_utf8_lossy(&body).contains("SECRET"), "{bad}");
    }
    let list = s.api("GET", &format!("/tasks/{t}/artifacts"), Value::Null).await;
    assert!(
        list.as_array().unwrap().iter().all(|e| e["path"] != "link.txt"),
        "{list}"
    );
}

/// A task in the inbox of a department an agent leads; that lead is woken to triage it.
async fn inbox_task(s: &Stack, lead_model: &str) -> String {
    // A lead's question waits for its answer (`assume`, the default, would go on).
    let lead = s.agent("lead", lead_model, json!({"ask_human": "block"})).await;
    s.api("PATCH", "/departments/general", json!({"lead_agent_id": lead}))
        .await;
    let t = s
        .api(
            "POST",
            "/tasks",
            json!({"title": "Inbox task", "department_id": "general"}),
        )
        .await;
    t["id"].as_str().unwrap().to_owned()
}

/// The lead's `triage` call reassigns the task without stopping the lead's own run.
#[tokio::test]
async fn a_lead_triages_without_stopping_its_own_run() {
    let s = Stack::start("").await;
    let helper = s.agent("helper", "fake:success", Value::Null).await;
    let t = inbox_task(&s, "fake:triage").await;
    let (me, tr) = (&s, &t);
    let run = wait_for("the lead's run ends", || async move {
        me.runs(tr)
            .await
            .into_iter()
            .find(|r| r["trigger"] == "triage" && r["status"] == "finished")
    })
    .await;
    assert_eq!(run["outcome"], "success", "{run}");
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(
        (&view["task"]["assignee_agent_id"], &view["task"]["triage"]),
        (&json!(helper), &json!(false))
    );
}

/// A lead that gave the task to nobody leaves it open and in the inbox, and a person hears of it.
#[tokio::test]
async fn an_untriaged_task_reaches_a_person() {
    let s = Stack::start("").await;
    let t = inbox_task(&s, "fake:success").await;
    assert_eq!(s.wait_run_outcome(&t).await["outcome"], "success");
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(
        (&view["task"]["status"], &view["task"]["triage"]),
        (&json!("open"), &json!(true))
    );
    let inbox = s.api("GET", "/inbox", Value::Null).await;
    assert_eq!(
        (&inbox[0]["kind"], &inbox[0]["task_id"]),
        (&json!("handover"), &json!(t)),
        "{inbox}"
    );
}

/// A lead that asks a person instead: a person also gets the hand-over card, and an answer wakes
/// the lead (no assignee yet) to triage again, on the task its question blocked.
#[tokio::test]
async fn a_lead_asking_a_person_is_woken_by_the_answer() {
    let s = Stack::start("").await;
    let helper = s.agent("helper", "fake:success", Value::Null).await;
    let t = inbox_task(&s, "fake:ask_then_finish").await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "waiting_human");
    let inbox = s.api("GET", "/inbox", Value::Null).await;
    let kinds: Vec<&str> = inbox
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"question") && kinds.contains(&"handover"), "{inbox}");
    let lead = run["agent_id"].as_str().unwrap();
    s.api(
        "PUT",
        &format!("/agents/{lead}/agent.md"),
        json!({"agent_md": "---\nname: lead\nmodel: fake:triage\n---\nx"}),
    )
    .await;
    s.api(
        "POST",
        &format!("/tasks/{t}/comments"),
        json!({"body": "Give it to helper."}),
    )
    .await;
    let (me, tr) = (&s, &t);
    let run = wait_for("the lead's second triage run ends", || async move {
        me.runs(tr)
            .await
            .into_iter()
            .find(|r| r["trigger"] == "triage" && r["outcome"] == "success")
    })
    .await;
    assert_eq!(run["agent_id"], lead);
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(view["task"]["assignee_agent_id"], helper);
}

/// A reviewer that asks a person blocks the task; the answer wakes the reviewer (not the
/// assignee) to finish its review on the blocked task. Without a verdict a person decides; with
/// one, a person is told only when the gate says so.
#[tokio::test]
async fn a_reviewer_asking_a_person_is_woken_by_the_answer() {
    let cases = [
        ("agent:reviewer", "fake:set_done", "done", None),
        (
            "agent:reviewer",
            "fake:success",
            "in_review",
            Some("@reviewer finished its review without a verdict"),
        ),
        (
            "agent:reviewer+human",
            "fake:set_done",
            "in_review",
            Some("reviewer approved"),
        ),
    ];
    for (gate, model, status, review) in cases {
        let s = Stack::start("").await;
        let reviewer = s
            .agent("reviewer", "fake:ask_then_finish", json!({"ask_human": "block"}))
            .await;
        s.api("PUT", "/settings/review_gate", json!({"value": gate})).await;
        let worker = s.agent("worker", "fake:set_done", Value::Null).await;
        let t = s.task(Some(&worker)).await;
        let (me, tr) = (&s, &t);
        wait_for("the reviewer asks", || async move {
            me.runs(tr)
                .await
                .into_iter()
                .find(|r| r["trigger"] == "review" && r["outcome"] == "waiting_human")
        })
        .await;
        let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
        assert_eq!(view["task"]["status"], "blocked");
        s.api(
            "PUT",
            &format!("/agents/{reviewer}/agent.md"),
            json!({"agent_md": format!("---\nname: reviewer\nmodel: {model}\n---\nx")}),
        )
        .await;
        s.api("POST", &format!("/tasks/{t}/comments"), json!({"body": "Use sdb."}))
            .await;
        wait_for("the reviewer finishes its review", || async move {
            me.runs(tr)
                .await
                .into_iter()
                .find(|r| r["trigger"] == "review" && r["outcome"] == "success")
        })
        .await;
        let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
        assert_eq!(view["task"]["status"], status, "{gate} {model}");
        let worker_runs = s.runs(&t).await.into_iter().filter(|r| r["agent_id"] == worker).count();
        assert_eq!(worker_runs, 1, "the answer was not for the assignee");
        let inbox = s.api("GET", "/inbox", Value::Null).await;
        let reviews: Vec<&str> = inbox
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["kind"] == "review")
            .map(|i| i["message"].as_str().unwrap())
            .collect();
        match review {
            None => assert!(reviews.is_empty(), "{inbox}"),
            Some(w) => assert!(reviews.len() == 1 && reviews[0].starts_with(w), "{inbox}"),
        }
    }
}

/// A person reassigning a task does not cut off an agent answering a mention on it.
#[tokio::test]
async fn reassigning_keeps_a_mentioned_agents_answer() {
    let s = Stack::start("").await;
    s.agent("expert", "fake:tool_call_long", Value::Null).await;
    let helper = s.agent("helper", "fake:success", Value::Null).await;
    let t = s.task(None).await;
    s.api(
        "POST",
        &format!("/tasks/{t}/comments"),
        json!({"body": "@expert any idea?"}),
    )
    .await;
    let (me, tr) = (&s, &t);
    wait_for("the mention run starts", || async move {
        me.runs(tr).await.into_iter().find(|r| r["status"] == "running")
    })
    .await;
    s.api("PATCH", &format!("/tasks/{t}"), json!({"assignee_agent_id": helper}))
        .await;
    let run = wait_for("the mention run ends", || async move {
        me.runs(tr)
            .await
            .into_iter()
            .find(|r| r["trigger"] == "mention" && r["status"] == "finished")
    })
    .await;
    assert_eq!(run["outcome"], "success", "{run}");
}

/// Spec §6.9: a question ends the run (no slot held); the answer wakes a fresh run.
#[tokio::test]
async fn question_ends_run_and_answer_wakes_agent() {
    let s = Stack::start("").await;
    let a = s
        .agent("asker", "fake:ask_then_finish", json!({"ask_human": "block"}))
        .await;
    let t = s.task(Some(&a)).await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "waiting_human", "{run}");
    let view = s.api("GET", &format!("/tasks/{t}"), Value::Null).await;
    assert_eq!(view["task"]["status"], "blocked");
    assert_eq!(s.api("GET", "/inbox", Value::Null).await[0]["kind"], "question");
    // The agent will finish next time; then a person answers.
    s.api(
        "PUT",
        &format!("/agents/{a}/agent.md"),
        json!({"agent_md": "---\nname: asker\nmodel: fake:success\n---\nx"}),
    )
    .await;
    s.api("POST", &format!("/tasks/{t}/comments"), json!({"body": "Use sdb."}))
        .await;
    let me = &s;
    let tr = &t;
    wait_for("second run succeeds", || async move {
        me.runs(tr)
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
    let s = Stack::start("").await;
    let a = s.agent("ops", "fake:approval_then_finish", Value::Null).await;
    let t = s.task(Some(&a)).await;
    let run = s.wait_run_outcome(&t).await;
    assert_eq!(run["outcome"], "waiting_human", "{run}");
    let approvals = s.api("GET", "/approvals", Value::Null).await;
    assert_eq!(approvals[0]["input"]["command"], "systemctl restart jellyfin");
    let id = approvals[0]["id"].as_str().unwrap().to_owned();
    s.api("POST", &format!("/approvals/{id}/decide"), json!({"allow": true}))
        .await;
    let me = &s;
    let tr = &t;
    wait_for("run after approval succeeds", || async move {
        me.runs(tr)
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
    let s = Stack::start("").await;
    let a = s.agent("heimdall", "fake:success", Value::Null).await;
    let r = s
        .api(
            "POST",
            "/routines",
            json!({"name": "check", "task_title": "Check the media server", "assignee_agent_id": a, "enabled": true}),
        )
        .await;
    let id = r["id"].as_str().unwrap().to_owned();
    let hook = s.api("POST", &format!("/routines/{id}/webhook"), Value::Null).await;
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
                .header("x-hyperhq-token", tok)
                .body(http_body_util::Full::new(hyper::body::Bytes::new()))
                .unwrap();
            let resp = sender.send_request(req).await.unwrap();
            let retry = resp
                .headers()
                .get("retry-after")
                .map(|v| v.to_str().unwrap().parse::<u64>().unwrap());
            (resp.status().as_u16(), retry)
        }
    };
    assert_eq!(call("wrong".into()).await.0, 401);
    assert_eq!(call(token.clone()).await, (200, None));
    let (status, retry) = call(token).await;
    assert_eq!(status, 429, "fired a moment ago");
    assert!(retry.is_some_and(|s| (1..=60).contains(&s)), "Retry-After {retry:?}");
    let tasks = s.api("GET", "/tasks", Value::Null).await;
    let t = tasks[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(s.wait_run_outcome(&t).await["outcome"], "success");
}

/// Live chat through the front: the agent answers, keeps its process between messages, and gets
/// HyperHQ's tools like every run.
#[tokio::test]
async fn chat_answers_and_gets_hyperhq_tools() {
    let s = Stack::start("").await;
    let a = s.agent("talker", "fake:success", Value::Null).await;
    let chat = s.api("POST", "/chats", json!({"agent_id": a})).await;
    let id = chat["id"].as_str().unwrap().to_owned();
    for text in ["hello", "and again"] {
        s.api("POST", &format!("/chats/{id}/messages"), json!({"body": text}))
            .await;
        let me = &s;
        let id2 = id.as_str();
        wait_for("the agent's answer", || async move {
            let c = me.api("GET", &format!("/chats/{id2}"), Value::Null).await;
            c["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "agent" && m["body"] == format!("You said: {text}"))
                .then_some(())
        })
        .await;
    }
    s.api("POST", &format!("/chats/{id}/close"), Value::Null).await;
    let dir = s
        .dir
        .path()
        .join("data/companies/lab/chats")
        .join(&id)
        .join(".fake-claude");
    let rec = wait_for("the chat process ended", || {
        let dir = dir.clone();
        async move {
            let f = std::fs::read_dir(&dir).ok()?.flatten().next()?;
            serde_json::from_str::<Value>(&std::fs::read_to_string(f.path()).ok()?).ok()
        }
    })
    .await;
    assert_eq!(
        rec["messages"].as_array().unwrap().len(),
        2,
        "one process for both messages"
    );
    assert!(
        rec["argv"].as_array().unwrap().iter().any(|a| a == "--mcp-config"),
        "{rec}"
    );
}

#[tokio::test]
async fn company_add_refuses_a_second_company() {
    let s = Stack::start("").await;
    let out = s.spawn(&["admin", "company-add", "two"]).wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already runs company"));
}

/// What `hyperhq setup` runs with the agent token on stdin, so System can probe CLI updates
/// without a second entry.
#[test]
fn cli_token_set_stores_the_probe_token_from_stdin() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("hyperhq.toml");
    std::fs::write(
        &config,
        format!(
            "data_dir = {:?}\nrun_dir = {:?}\n",
            dir.path().join("data"),
            dir.path().join("run")
        ),
    )
    .unwrap();
    let mut child = std::process::Command::new(support::hyperhq_bin())
        .arg("--config")
        .arg(&config)
        .args(["admin", "cli-token-set"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"sk-ant-oat01-wizard\n").unwrap();
    assert!(child.wait().unwrap().success());
    let file = dir.path().join("data/cli-probe.token");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "sk-ant-oat01-wizard");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
}

/// Spec §11: without the sandbox an agent could read company.db and secret.key, so a worker with
/// `sandbox = "off"` (also the default) starts only on a machine marked `dev = true`.
#[test]
fn worker_refuses_to_run_unsandboxed_without_dev() {
    let dir = tempfile::Builder::new().prefix("ghq").tempdir_in("/tmp").unwrap();
    let config = dir.path().join("hyperhq.toml");
    std::fs::write(
        &config,
        format!(
            "data_dir = {:?}\nrun_dir = {:?}\n",
            dir.path().join("data"),
            dir.path().join("run")
        ),
    )
    .unwrap();
    let mut child = std::process::Command::new(support::hyperhq_bin())
        .arg("--config")
        .arg(&config)
        .args(["worker", "--company", support::COMPANY])
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            child.kill().unwrap();
            panic!("the worker started without a sandbox");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    // 78: a configuration error, which the unit's RestartPreventExitStatus= does not restart.
    assert_eq!(out.status.code(), Some(78), "{stderr}");
    assert!(stderr.contains("dev = true"), "{stderr}");
}

/// Starts `hyperhq <args>` with `extra` appended to a minimal config; its exit code and stderr.
fn exit_of(extra: &str, args: &[&str]) -> (Option<i32>, String) {
    let dir = tempfile::Builder::new().prefix("ghq").tempdir_in("/tmp").unwrap();
    let config = dir.path().join("hyperhq.toml");
    let run_dir = extra.lines().find(|l| l.starts_with("run_dir")).map_or_else(
        || format!("run_dir = {:?}\n", dir.path().join("run")),
        |_| String::new(),
    );
    std::fs::write(
        &config,
        format!("data_dir = {:?}\n{run_dir}{extra}\n", dir.path().join("data"))
            .replace("$DIR", &dir.path().to_string_lossy()),
    )
    .unwrap();
    let mut child = std::process::Command::new(support::hyperhq_bin())
        .arg("--config")
        .arg(&config)
        .args(args)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            child.kill().unwrap();
            panic!("hyperhq {args:?} started despite: {extra}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = child.wait_with_output().unwrap();
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// Configuration errors the front and the worker would otherwise only hit while starting end with
/// 78, which the units' RestartPreventExitStatus= does not restart.
#[test]
fn start_time_config_errors_exit_78() {
    let long = format!("run_dir = \"$DIR/{}\"", "r".repeat(110));
    let front = ["front"];
    let worker = ["worker", "--company", support::COMPANY];
    for (extra, args, says) in [
        (
            "front_socket_group = \"nosuchgroup-hyperhq-test\"",
            &front[..],
            "does not exist",
        ),
        (long.as_str(), &front[..], "shorter run_dir"),
        (&format!("dev = true\n{long}"), &worker[..], "shorter run_dir"),
        (
            "[notify]\ntelegram_bot_token_file = \"$DIR/missing.token\"",
            &front[..],
            "missing.token",
        ),
        (
            "[notify.smtp]\nhost = \"localhost\"\nusername = \"u\"\npassword_file = \"$DIR/missing.pw\"\nfrom = \"a@b.c\"",
            &front[..],
            "missing.pw",
        ),
    ] {
        let (code, stderr) = exit_of(extra, args);
        assert_eq!(code, Some(78), "{extra}: {stderr}");
        assert!(stderr.contains(says), "{extra}: {stderr}");
    }
}

/// Spec §11: the one worker is a single point of failure, so its scheduler tick pings systemd's
/// watchdog (`WatchdogSec=` in the unit restarts a worker whose ticks stop). Before the first tick
/// it reports `READY=1` (`Type=notify`).
#[tokio::test]
async fn worker_notifies_systemd_ready_then_watchdog() {
    let mut s = Stack::start("").await;
    s.stop_worker();
    let path = s.dir.path().join("notify.sock");
    let sock = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let w = std::process::Command::new(support::hyperhq_bin())
        .arg("--config")
        .arg(&s.config)
        .args(["worker", "--company", support::COMPANY])
        .env("PATH", "/usr/bin:/bin")
        .env("RUST_LOG", "warn")
        .env("NOTIFY_SOCKET", &path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    s.workers.push((support::COMPANY.to_owned(), w));
    let mut buf = [0u8; 64];
    let n = sock.recv(&mut buf).expect("READY within 10 s");
    assert_eq!(&buf[..n], b"READY=1");
    let n = sock.recv(&mut buf).expect("a watchdog ping within 10 s");
    assert_eq!(&buf[..n], b"WATCHDOG=1");
}

#[tokio::test]
async fn mcp_over_the_front_takes_run_tokens_only() {
    let s = Stack::start("").await;
    let a = s
        .agent(
            "a",
            "fake:sigint_graceful",
            json!({"limits": {"silence_timeout_min": 0, "max_run_min": 0}}),
        )
        .await;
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
    let token_file = s
        .dir
        .path()
        .join("data/companies")
        .join(support::COMPANY)
        .join("run-secrets")
        .join(&run_id)
        .join("token");
    let tf = token_file.clone();
    wait_for("token file", || {
        let tf = tf.clone();
        async move { tf.exists().then_some(()) }
    })
    .await;
    let token = std::fs::read_to_string(&token_file).unwrap();
    let base = format!("http://127.0.0.1:{}/api/company", s.port);

    // The bridge as a runner starts it: over the front's public port.
    let tools_list = || {
        let mut bridge = std::process::Command::new(support::hyperhq_bin())
            .args(["mcp-stdio", "--url", &format!("{base}/mcp"), "--token-file"])
            .arg(&token_file)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::{BufRead, Write};
        let mut stdin = bridge.stdin.take().unwrap();
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list"}}"#).unwrap();
        let mut line = String::new();
        std::io::BufReader::new(bridge.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let _ = bridge.kill();
        let _ = bridge.wait();
        serde_json::from_str::<Value>(&line).unwrap()
    };
    // This run runs on the server: its token is worth nothing from outside.
    let refused = tools_list();
    assert_eq!(refused["error"]["code"], -32000, "{refused}");
    // A runner's run reaches its tools through the front.
    let db = rusqlite::Connection::open(
        s.dir
            .path()
            .join("data/companies")
            .join(support::COMPANY)
            .join("company.db"),
    )
    .unwrap();
    db.execute("UPDATE runs SET runner='mac' WHERE id=?1", [&run_id])
        .unwrap();
    let reply = tools_list();
    let names: Vec<&str> = reply["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"))
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"create_subtask"), "{names:?}");

    let http = reqwest::Client::new();
    let status = |r: reqwest::Response| r.status().as_u16();
    // A run token works on the MCP routes only.
    let other = http
        .get(format!("{base}/tasks"))
        .header("authorization", format!("Run {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(status(other), 404, "a run token on the normal API");
    let wrong = http
        .get(format!("{base}/mcp/tools"))
        .header("authorization", "Run deadbeef")
        .send()
        .await
        .unwrap();
    assert_eq!(status(wrong), 401, "an unknown run token");
    let junk = http
        .get(format!("{base}/mcp/tools"))
        .header("authorization", "Run x y")
        .send()
        .await
        .unwrap();
    assert_eq!(status(junk), 401, "a token that is not hex");
    let call = http
        .post(format!("{base}/mcp/call"))
        .header("authorization", format!("Run {token}"))
        .json(&json!({"name": "get_task", "arguments": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(status(call), 200, "a tool call through the front");
    for (method, path) in [
        ("GET", "mcp/call"),
        ("POST", "mcp/tools"),
        ("GET", "mcp/tools/"),
        ("GET", "mcp//tools"),
        ("GET", "mcp%2Ftools"),
    ] {
        let r = http
            .request(method.parse().unwrap(), format!("{base}/{path}"))
            .header("authorization", format!("Run {token}"))
            .send()
            .await
            .unwrap();
        assert_eq!(status(r), 404, "{method} {path}");
    }
    // People and service keys do not reach the MCP routes, nor anyone the worker's internals.
    let (code, _) = s.front_get("/api/company/mcp/tools").await;
    assert_eq!(code, 404, "a session on the MCP routes");
    let key = s
        .api(
            "POST",
            "/service-keys",
            json!({"name": "probe", "scopes": ["tasks:read"]}),
        )
        .await;
    let sk = http
        .get(format!("{base}/mcp/tools"))
        .header("authorization", format!("Bearer {}", key["token"].as_str().unwrap()))
        .send()
        .await
        .unwrap();
    assert_eq!(status(sk), 404, "a service key on the MCP routes");
    let (code, _) = s.front_get("/api/company/health").await;
    assert_eq!(code, 404);
    let internal = http
        .post(format!("{base}/internal/routines/x/webhook"))
        .header("authorization", format!("Run {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(status(internal), 404);
    s.api("POST", &format!("/runs/{run_id}/stop"), Value::Null).await;
    s.wait_run_outcome(&t).await;
}

#[tokio::test]
async fn a_runner_pairs_and_polls_through_the_front() {
    let s = Stack::start("").await;
    let code = s
        .api("POST", "/runners", json!({"name": "mac", "labels": ["xcode"]}))
        .await["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let base = format!("http://127.0.0.1:{}/api/company", s.port);
    let http = reqwest::Client::new();
    let send = |method: &str, path: &str, bearer: &str, body: Value| {
        http.request(method.parse().unwrap(), format!("{base}/{path}"))
            .bearer_auth(bearer)
            .json(&body)
            .send()
    };
    let r = send("POST", "runner/pair", &code, json!({"password": "pw"}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let pair = r.json::<Value>().await.unwrap();
    let token = pair["token"].as_str().unwrap().to_owned();
    let root = pair["root_token"].as_str().unwrap().to_owned();
    let r = send("POST", "runner/poll", &token, json!({"protocol": 1}))
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let (_, list) = s.front_get("/api/company/runners").await;
    assert_eq!(list[0]["online"], true, "{list}");
    // The token reaches the runner routes and nothing else.
    for (method, path) in [("GET", "tasks"), ("GET", "mcp/tools"), ("GET", "runners")] {
        let r = send(method, path, &token, Value::Null).await.unwrap();
        assert_eq!(r.status().as_u16(), 404, "{method} {path}");
    }
    // So does root's, which is another one.
    for (path, bearer, want) in [
        ("runner/root/poll", &root, 200),
        ("runner/root/poll", &token, 401),
        ("runner/poll", &root, 401),
    ] {
        let r = send("POST", path, bearer, json!({"running": null})).await.unwrap();
        assert_eq!(r.status().as_u16(), want, "{path}");
    }
    for (method, path) in [("GET", "tasks"), ("GET", "mcp/tools"), ("GET", "runners")] {
        let r = send(method, path, &root, Value::Null).await.unwrap();
        assert_eq!(r.status().as_u16(), 404, "root's token: {method} {path}");
    }
    let (code_status, _) = s.front_request("POST", "/api/company/runner/poll", json!({})).await;
    assert_eq!(code_status, 404, "a session on the runner routes");
    let r = send("POST", "runner/poll", "ghq_rk_other_x", json!({})).await.unwrap();
    assert_eq!(r.status().as_u16(), 401, "another company's token");
}
