//! HyperGate (§8.11): `server_read` and `server_run` go to the gate named `hypergate` over
//! version 2 of `docs/approval-gate-interface.md`. The call waits like `request_sudo`; without a
//! final state in time the task is parked in the gate machinery (`gates::poll_loop`).

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::api::{ApiError, ApiResult, WorkerState, db, task_or_404};
use super::audit::{self, Who};
use super::gates::{self, Gate};
use super::mcp::RunCaller;
use super::scheduler::Scheduler;
use super::store;
use crate::db::now_ms;
use crate::run::outcome::StopReason;

pub const GATE: &str = "hypergate";
/// The local copy of what runs (`gate_requests.detail`); the gate always gets all of it.
const DETAIL_MAX: usize = 4000;

/// The v2 fields of `server_read`.
pub fn read_fields(args: &Value) -> ApiResult<Value> {
    let name = text(args, "name").ok_or_else(|| ApiError::BadRequest("`name` is required".into()))?;
    let mut fields = json!({"kind": "read", "name": name});
    match args.get("args") {
        None | Some(Value::Null) => {}
        Some(a) if a.as_object().is_some_and(|o| o.values().all(Value::is_string)) => fields["args"] = a.clone(),
        Some(_) => return Err(ApiError::BadRequest("`args` maps names to text values".into())),
    }
    Ok(fields)
}

/// The v2 fields of `server_run`: exactly one of `command`, `script` or `routine`. A routine is
/// free, so it takes no free text: its `reason` is not sent.
pub fn run_fields(args: &Value) -> ApiResult<Value> {
    let reason = || text(args, "reason").ok_or_else(|| ApiError::BadRequest("`reason` is required".into()));
    match (text(args, "command"), text(args, "script"), text(args, "routine")) {
        (None, None, Some(r)) => Ok(json!({"kind": "routine", "name": r})),
        (Some(c), None, None) => Ok(json!({"kind": "command", "command": c, "reason": reason()?})),
        (None, Some(s), None) => Ok(json!({"kind": "command", "script": s, "reason": reason()?})),
        _ => Err(ApiError::BadRequest(
            "Give exactly one of `command`, `script` or `routine`.".into(),
        )),
    }
}

fn text(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

/// `action` and `detail` of the local row: `<kind> on <target>` and what runs.
fn describe(target: &str, f: &Value) -> (String, String) {
    let kind = f["kind"].as_str().unwrap_or_default();
    let name = f["name"].as_str().unwrap_or_default();
    let detail = match (kind, f["command"].as_str(), f["script"].as_str()) {
        (_, Some(c), _) => c.to_owned(),
        (_, _, Some(s)) => format!("script, {} bytes", s.len()),
        ("read", ..) if f.get("args").is_some() => format!("{name} {}", f["args"]),
        _ => name.to_owned(),
    };
    let mut end = detail.len().min(DETAIL_MAX);
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{kind} on {target}"), detail[..end].to_owned())
}

/// Submits `fields` for `target` and waits for the outcome, like `request_sudo`.
pub async fn request(st: &WorkerState, caller: &RunCaller, target: String, fields: Value) -> ApiResult<Value> {
    if !caller.servers_usable() || !caller.servers.contains(&target) {
        return Err(ApiError::Forbidden);
    }
    let (action, detail) = describe(&target, &fields);
    let held = now_ms() + (st.sudo_wait + Duration::from_secs(10)).as_millis() as i64;
    let (c2, vault, a2) = (caller.clone(), st.sched.vault().cloned(), action.clone());
    let (gate, token, id, title) = db(st, move |c| {
        let gate = gates::get(c, GATE)?
            .ok_or_else(|| ApiError::BadRequest(format!("no approval gate named {GATE} is set up")))?;
        let token = gates::token(c, vault.as_deref(), &gate).map_err(|e| ApiError::BadRequest(format!("{e:#}")))?;
        let title = task_or_404(c, &c2.task_id)?.title;
        let id = gates::insert(c, GATE, &c2.task_id, &c2.agent_id, &a2, &detail)
            .map_err(|e| ApiError::BadRequest(format!("{e:#}")))?;
        c.execute(
            "UPDATE gate_requests SET held_until_ms=?2 WHERE id=?1",
            params![id, held],
        )?;
        Ok((gate, token, id, title))
    })
    .await?;
    let mut body = fields;
    body["request_id"] = json!(id);
    body["target"] = json!(target);
    body["company"] = json!(st.company);
    body["agent"] = json!(caller.agent_name);
    body["task"] = json!({"id": caller.task_id, "title": title});
    // A task of its own: a dropped connection must not leave the request half sent or half parked.
    let job = Sent {
        sched: st.sched.clone(),
        caller: caller.clone(),
        gate,
        token,
        id,
        target,
        action,
    };
    tokio::spawn(job.run(body, st.sudo_wait))
        .await
        .map_err(anyhow::Error::from)?
}

struct Sent {
    sched: Arc<Scheduler>,
    caller: RunCaller,
    gate: Gate,
    token: String,
    id: String,
    target: String,
    action: String,
}

enum Step {
    Wait,
    Final(Value),
    Ended,
    Parked,
}

impl Sent {
    async fn run(self, body: Value, limit: Duration) -> ApiResult<Value> {
        // From before the submit: the whole call stays within `mcp-stdio`'s 300 s.
        let deadline = tokio::time::Instant::now() + limit;
        let submitted = gates::submit_body(&self.gate, &self.token, &body)
            .await
            .map_err(|e| format!("{e:#}"));
        let (id, result, kind) = (self.id.clone(), submitted.clone(), body["kind"].clone());
        let (me, target) = (self.caller.clone(), self.target.clone());
        self.sched
            .db()
            .call(move |c| {
                let tx = c.transaction()?;
                match &result {
                    Ok(gate_id) => {
                        tx.execute("UPDATE gate_requests SET gate_id=?2 WHERE id=?1", params![id, gate_id])?;
                        let what = json!({"gate": GATE, "kind": kind, "target": target});
                        audit::record(&tx, me.actor().who(), "gate.request", &id, &what)?;
                    }
                    Err(_) => {
                        tx.execute("DELETE FROM gate_requests WHERE id=?1", [&id])?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
        let gate_id =
            submitted.map_err(|e| ApiError::BadRequest(format!("HyperGate did not take the request: {e}")))?;
        loop {
            // Not known or not reachable counts as not final yet; the poll loop handles it later.
            let s = gates::state(&self.gate, &self.token, &gate_id).await.ok().flatten();
            let late = tokio::time::Instant::now() >= deadline;
            let stopping = self.sched.is_stopping(&self.caller.run_id);
            let (me, id, target) = (self.caller.clone(), self.id.clone(), self.target.clone());
            let step = self
                .sched
                .db()
                .call(move |c| step(c, &me, &id, &target, s, late, stopping))
                .await?;
            match step {
                Step::Wait => {}
                Step::Final(v) => return Ok(v),
                Step::Ended => return Err(ApiError::Unauthorized),
                Step::Parked => {
                    self.sched
                        .stop_run_soon(self.caller.run_id.clone(), StopReason::WaitingHuman);
                    let message = format!(
                        "No decision yet on {}. Stop now: this run ends and you are woken with the decision; read the \
                         result with get_approval. Do not send the request again.",
                        self.action
                    );
                    return Ok(json!({"request_id": self.id, "message": message}));
                }
            }
            let next = deadline.min(tokio::time::Instant::now() + Duration::from_secs(1));
            tokio::time::sleep_until(next).await;
        }
    }
}

/// Moves a waiting request on, in one transaction. Both ends act only on a row that is still
/// pending: the poll loop may apply the same final state once the hold has run out.
fn step(
    c: &mut Connection,
    caller: &RunCaller,
    id: &str,
    target: &str,
    s: Option<gates::State>,
    late: bool,
    stopping: bool,
) -> anyhow::Result<Step> {
    let tx = c.transaction()?;
    let alive = !stopping
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE id=?1 AND status='running')",
            [&caller.run_id],
            |r| r.get::<_, bool>(0),
        )?;
    let out = match s.filter(|s| gates::FINAL.contains(&s.state.as_str())) {
        _ if !alive => {
            tx.execute("UPDATE gate_requests SET held_until_ms=0 WHERE id=?1", [id])?;
            Step::Ended
        }
        Some(s) => {
            let n = tx.execute("DELETE FROM gate_requests WHERE id=?1 AND state='pending'", [id])?;
            if n > 0 {
                audit::record(&tx, Who::SYSTEM, "gate.final", id, &json!({"state": s.state}))?;
            }
            let r = s.result.as_ref();
            Step::Final(json!({
                "state": s.state, "reason": s.reason,
                "exit_code": r.and_then(|r| r.exit_code), "output": r.map(|r| r.output.as_str()),
                "truncated": r.is_some_and(|r| r.truncated),
            }))
        }
        None if late => {
            let n = tx.execute(
                "UPDATE gate_requests SET held_until_ms=0 WHERE id=?1 AND state='pending'",
                [id],
            )?;
            if n > 0 {
                super::approvals::block(&tx, caller)?;
                store::upsert_inbox_ref(
                    &tx,
                    "gate",
                    Some(&caller.task_id),
                    Some(&caller.run_id),
                    None,
                    &format!(
                        "{} waits for HyperGate on {target}. Decide in HyperGate's Telegram bot.",
                        caller.agent_name
                    ),
                )?;
            }
            Step::Parked
        }
        None => Step::Wait,
    };
    tx.commit()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use crate::run::outcome::StopReason;
    use crate::worker::gates;
    use crate::worker::mcp::tests::{
        Fx, add_admin, call, fx_with, helper_run, human, notified_refs, queued_triggers, task_status, text,
    };
    use axum::Router;
    use axum::body::Body;
    use axum::extract::Path;
    use axum::http::Request;
    use axum::routing::{get, post};
    use http_body_util::BodyExt;
    use rusqlite::params;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tower::ServiceExt;

    type Shared = Arc<Mutex<Value>>;

    /// A v2 gate: records submits and answers every `GET` with `state`.
    async fn fake_gate(state: Value) -> (String, Arc<Mutex<Vec<Value>>>, Shared) {
        let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
        let state: Shared = Arc::new(Mutex::new(state));
        let (s1, s2) = (seen.clone(), state.clone());
        let app = Router::new()
            .route(
                "/v1/requests",
                post(move |axum::Json(b): axum::Json<Value>| {
                    let s = s1.clone();
                    async move {
                        s.lock().unwrap().push(b);
                        (
                            axum::http::StatusCode::CREATED,
                            axum::Json(json!({"gate_id": "g1", "state": "pending"})),
                        )
                    }
                }),
            )
            .route(
                "/v1/requests/{id}",
                get(move |Path(_id): Path<String>| {
                    let s = s2.clone();
                    async move { axum::Json(s.lock().unwrap().clone()) }
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await });
        (url, seen, state)
    }

    const PENDING: &str = r#"{"state": "pending", "decidable_elsewhere": false}"#;

    fn approved(output: &str) -> Value {
        json!({"state": "approved", "reason": null, "decidable_elsewhere": false,
               "result": {"exit_code": 0, "output": output, "truncated": false}})
    }

    /// Registers the gate `hypergate` and gives `lead` the server `web01`.
    async fn setup(fx: &Fx, state: Value) -> (Arc<Mutex<Vec<Value>>>, Shared) {
        let (url, seen, state) = fake_gate(state).await;
        add_admin(fx).await;
        human(fx, "PUT", "/secrets/HYPERGATE_TOKEN", json!({"value": "t0ken"})).await;
        human(
            fx,
            "PUT",
            "/gates/hypergate",
            json!({"name": "hypergate", "url": url, "token_secret": "HYPERGATE_TOKEN"}),
        )
        .await;
        (seen, state)
    }

    async fn give_servers(fx: &Fx, agent: &'static str, servers: &[&str]) {
        let servers: Vec<String> = servers.iter().map(|s| s.to_string()).collect();
        fx.st
            .sched
            .db()
            .call(move |c| {
                let id: String = c.query_row("SELECT id FROM agents WHERE name=?1", [agent], |r| r.get(0))?;
                let mut doc = crate::worker::agents::doc_of(c, &id)?.unwrap();
                doc.front.servers = servers;
                c.execute(
                    "UPDATE agents SET front=?2 WHERE id=?1",
                    params![id, serde_json::to_string(&doc.front)?],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn tools(fx: &Fx, token: &str) -> Vec<Value> {
        let req = Request::builder()
            .uri("/mcp/tools")
            .header("authorization", format!("Run {token}"))
            .body(Body::empty())
            .unwrap();
        let resp = fx.app.clone().oneshot(req).await.unwrap();
        let v: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        v.as_array().unwrap().clone()
    }

    async fn tool_names(fx: &Fx, token: &str) -> Vec<String> {
        tools(fx, token)
            .await
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn one<T: rusqlite::types::FromSql + Send + 'static>(fx: &Fx, sql: &'static str) -> T {
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }

    fn has_server_tools(names: &[String]) -> bool {
        names.iter().any(|n| n == "server_read" || n == "server_run")
    }

    #[tokio::test]
    async fn server_tools_need_the_server() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let (seen, _) = setup(&fx, approved("ok")).await;
        assert!(!has_server_tools(&tool_names(&fx, &fx.token).await));
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_read",
            json!({"target": "web01", "name": "disk"}),
        )
        .await;
        assert_eq!(v["isError"], true, "{v}");

        give_servers(&fx, "lead", &["web01"]).await;
        let names = tool_names(&fx, &fx.token).await;
        assert!(names.contains(&"server_read".to_owned()) && names.contains(&"server_run".to_owned()));
        for t in tools(&fx, &fx.token).await.iter().filter(|t| t["name"] == "server_run") {
            assert_eq!(
                t["inputSchema"]["properties"]["target"]["enum"],
                json!(["web01"]),
                "{t}"
            );
        }
        let (_, v) = call(&fx, &fx.token, "server_read", json!({"target": "db01", "name": "disk"})).await;
        assert_eq!(v["isError"], true, "another target: {v}");

        // A reviewer is not the assignee: a later decision could not wake it.
        give_servers(&fx, "helper", &["web01"]).await;
        let reviewer = helper_run(&fx, "review").await;
        assert!(!has_server_tools(&tool_names(&fx, &reviewer).await));
        let (_, v) = call(
            &fx,
            &reviewer,
            "server_read",
            json!({"target": "web01", "name": "disk"}),
        )
        .await;
        assert_eq!(v["isError"], true, "{v}");
        assert!(seen.lock().unwrap().is_empty(), "nothing was submitted");
    }

    #[tokio::test]
    async fn a_quick_answer_comes_back_in_the_call() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let (seen, _) = setup(&fx, approved("Filesystem 42%")).await;
        give_servers(&fx, "lead", &["web01"]).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_read",
            json!({"target": "web01", "name": "unit-logs", "args": {"unit": "nginx", "since": "1h"}}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let out: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(out["state"], "approved");
        assert_eq!(out["exit_code"], 0);
        assert_eq!(out["output"], "Filesystem 42%");
        let body = seen.lock().unwrap()[0].clone();
        assert_eq!(body["kind"], "read");
        assert_eq!(body["target"], "web01");
        assert_eq!(body["name"], "unit-logs");
        assert_eq!(body["args"]["unit"], "nginx");
        assert_eq!(body["company"], "lab");
        assert_eq!(body["agent"], "lead");
        assert_eq!(body["task"]["id"], fx.task.as_str());
        assert!(body["request_id"].is_string());
        for absent in ["command", "script", "reason", "action", "detail"] {
            assert!(body.get(absent).is_none(), "{absent}: {body}");
        }
        assert_eq!(
            one::<i64>(&fx, "SELECT COUNT(*) FROM gate_requests").await,
            0,
            "no row left"
        );
        assert_eq!(one::<i64>(&fx, "SELECT COUNT(*) FROM inbox WHERE kind='gate'").await, 0);
        assert_ne!(task_status(&fx).await, "blocked");
    }

    #[tokio::test]
    async fn server_run_takes_one_of_command_script_or_routine() {
        let fx = fx_with(Duration::from_secs(30)).await;
        let (seen, _) = setup(&fx, approved("done")).await;
        give_servers(&fx, "lead", &["web01"]).await;
        for bad in [
            json!({"target": "web01", "reason": "r"}),
            json!({"target": "web01", "command": "id", "script": "id\n", "reason": "r"}),
            json!({"target": "web01", "command": "id", "routine": "restart-nginx", "reason": "r"}),
            json!({"target": "web01", "command": "id"}),
            json!({"target": "web01", "script": "id\n"}),
        ] {
            let (_, v) = call(&fx, &fx.token, "server_run", bad.clone()).await;
            assert_eq!(v["isError"], true, "{bad}: {v}");
        }
        assert!(seen.lock().unwrap().is_empty());
        for good in [
            json!({"target": "web01", "routine": "restart-nginx", "reason": "ignored"}),
            json!({"target": "web01", "command": "systemctl restart nginx", "reason": "stuck"}),
            json!({"target": "web01", "script": "set -e\napt-get update\n", "reason": "updates"}),
        ] {
            let (_, v) = call(&fx, &fx.token, "server_run", good.clone()).await;
            assert_eq!(v["isError"], false, "{good}: {v}");
        }
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0]["kind"], "routine");
        assert_eq!(seen[0]["name"], "restart-nginx");
        assert!(seen[0].get("reason").is_none(), "a free action takes no free text");
        assert_eq!(seen[1]["kind"], "command");
        assert_eq!(seen[1]["command"], "systemctl restart nginx");
        assert_eq!(seen[1]["reason"], "stuck");
        assert!(seen[1].get("script").is_none());
        assert_eq!(seen[2]["kind"], "command");
        assert_eq!(seen[2]["script"], "set -e\napt-get update\n");
        assert!(seen[2].get("command").is_none());
    }

    #[tokio::test]
    async fn no_decision_parks_the_task() {
        let fx = fx_with(Duration::from_secs(1)).await;
        let (_, state) = setup(&fx, serde_json::from_str(PENDING).unwrap()).await;
        give_servers(&fx, "lead", &["web01"]).await;
        let mut stopped = fx.st.sched.watch_stop(&fx.run).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "server_run",
            json!({"target": "web01", "command": "systemctl restart nginx", "reason": "stuck"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let parked: Value = serde_json::from_str(&text(&v)).unwrap();
        assert!(parked["message"].as_str().unwrap().contains("No decision yet"), "{v}");
        assert_eq!(task_status(&fx).await, "blocked");
        assert_eq!(
            notified_refs(&fx, "gate").await,
            [None],
            "no buttons: HyperGate decides"
        );
        let end = tokio::time::timeout(Duration::from_secs(5), stopped.wait_for(Option::is_some)).await;
        assert_eq!(*end.unwrap().unwrap(), Some(StopReason::WaitingHuman));
        assert_eq!(one::<i64>(&fx, "SELECT held_until_ms FROM gate_requests").await, 0);
        assert_eq!(
            one::<String>(&fx, "SELECT detail FROM gate_requests").await,
            "systemctl restart nginx"
        );

        // The poll loop's turn: the owner said yes in HyperGate's bot.
        *state.lock().unwrap() = approved("restarted");
        let req = fx
            .st
            .sched
            .db()
            .call(|c| gates::requests(c, true))
            .await
            .unwrap()
            .remove(0);
        gates::refresh(&fx.st.sched, req).await.unwrap();
        assert!(queued_triggers(&fx).await.contains(&"approval".to_owned()), "woken");
        assert_eq!(
            one::<i64>(
                &fx,
                "SELECT COUNT(*) FROM inbox WHERE kind='gate' AND resolved_ms IS NULL"
            )
            .await,
            0
        );
        let (_, v) = call(
            &fx,
            &fx.token,
            "get_approval",
            json!({"request_id": parked["request_id"]}),
        )
        .await;
        let out: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(out["state"], "approved", "{out}");
        assert_eq!(out["result"]["output"], "restarted", "{out}");
        assert_eq!(out["result"]["exit_code"], 0);
    }

    #[tokio::test]
    async fn a_run_that_ends_leaves_the_request_to_the_poll_loop() {
        let fx = fx_with(Duration::from_secs(30)).await;
        setup(&fx, serde_json::from_str(PENDING).unwrap()).await;
        give_servers(&fx, "lead", &["web01"]).await;
        let (app_fx, token) = (&fx, fx.token.clone());
        let asking = call(
            app_fx,
            &token,
            "server_run",
            json!({"target": "web01", "command": "id", "reason": "r"}),
        );
        let ending = async {
            // Sent and held: the poll loop leaves it to the waiting call.
            for _ in 0..50 {
                if one::<i64>(&fx, "SELECT COUNT(*) FROM gate_requests WHERE gate_id<>''").await == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let pending = fx.st.sched.db().call(|c| gates::requests(c, true)).await.unwrap();
            assert!(pending.is_empty(), "held rows are not polled");
            let run = fx.run.clone();
            fx.st
                .sched
                .db()
                .call(move |c| Ok(c.execute("UPDATE runs SET status='finished' WHERE id=?1", [run])?))
                .await
                .unwrap();
        };
        let ((_, v), ()) = tokio::join!(asking, ending);
        assert_eq!(v["isError"], true, "{v}");
        assert_eq!(one::<i64>(&fx, "SELECT held_until_ms FROM gate_requests").await, 0);
        let pending = fx.st.sched.db().call(|c| gates::requests(c, true)).await.unwrap();
        assert_eq!(pending.len(), 1, "the poll loop takes it over");
    }
}
