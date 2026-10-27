//! GuildHQ's own tools for agents (spec §8), served on the worker socket under `/mcp/*` and
//! reached by the CLI through `guildhq mcp-stdio`. Every call carries the run's token; the tools
//! act as that agent, limited to its run's task, its sub-tasks and tasks it created.

use std::sync::Arc;

use axum::Json;
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::api::{self, ApiError, ApiResult, TaskUpdate, WorkerState, db, task_or_404};
use super::authz::{Actor, ActorKind};
use super::domain;
use super::store::{self, NewTask};

/// The run a tool call belongs to.
#[derive(Debug, Clone)]
pub struct RunCaller {
    pub run_id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub task_id: String,
}

impl RunCaller {
    fn actor(&self) -> Actor {
        Actor {
            kind: ActorKind::Agent,
            id: self.agent_id.clone(),
            name: self.agent_name.clone(),
            role: None,
            scopes: vec![],
        }
    }
}

impl FromRequestParts<Arc<WorkerState>> for RunCaller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &Arc<WorkerState>) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Run "))
            .ok_or(ApiError::Unauthorized)?;
        let hash = crate::auth::sha256_hex(token);
        let caller = db(st, move |c| {
            Ok(c.query_row(
                "SELECT r.id, r.agent_id, a.name, r.task_id FROM runs r JOIN agents a ON a.id=r.agent_id
                 WHERE r.token_hash=?1 AND r.status='running' AND r.task_id IS NOT NULL",
                [hash],
                |r| {
                    Ok(RunCaller {
                        run_id: r.get(0)?,
                        agent_id: r.get(1)?,
                        agent_name: r.get(2)?,
                        task_id: r.get(3)?,
                    })
                },
            )
            .optional()?)
        })
        .await?;
        caller.ok_or(ApiError::Unauthorized)
    }
}

fn schema(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub fn tools() -> Vec<Value> {
    let task_id = json!({"type": "string", "description": "Defaults to the task of this run."});
    vec![
        json!({"name": "get_task", "description": "Read a task: title, description, status, labels, dependencies and sub-tasks.",
               "inputSchema": schema(json!({"task_id": task_id}), &[])}),
        json!({"name": "get_comments", "description": "Read a task's comments, newest first. Page back with `before_ms` (the created_ms of the oldest comment you have).",
               "inputSchema": schema(json!({"task_id": task_id, "before_ms": {"type": "integer"}, "limit": {"type": "integer", "maximum": 50}}), &[])}),
        json!({"name": "comment", "description": "Post a comment to a task's thread.",
               "inputSchema": schema(json!({"body": {"type": "string"}, "task_id": task_id}), &["body"])}),
        json!({"name": "set_status", "description": "Set a task's status: in_progress, in_review, done or blocked.",
               "inputSchema": schema(json!({"status": {"type": "string", "enum": ["in_progress", "in_review", "done", "blocked"]}, "task_id": task_id}), &["status"])}),
        json!({"name": "create_subtask", "description": "Delegate: create a sub-task of this run's task, optionally assigned to another agent by name. You are woken when all sub-tasks are finished.",
               "inputSchema": schema(json!({"title": {"type": "string"}, "description": {"type": "string"}, "assignee": {"type": "string", "description": "Agent name"}, "depends_on": {"type": "array", "items": {"type": "string"}}}), &["title"])}),
        json!({"name": "approve", "description": "Permission prompts of the claude CLI (internal; not for agents).",
               "inputSchema": {"type": "object", "properties": {"tool_name": {"type": "string"}, "input": {"type": "object"}}, "additionalProperties": true}}),
        json!({"name": "report", "description": "Set the short report posted to the task thread when this run ends (instead of your last message).",
               "inputSchema": schema(json!({"text": {"type": "string"}}), &["text"])}),
    ]
}

pub async fn list_tools(_caller: RunCaller) -> Json<Value> {
    Json(json!(tools()))
}

#[derive(Deserialize)]
pub struct CallBody {
    name: String,
    #[serde(default)]
    arguments: Value,
}

/// MCP tool results: text content, `isError` for failures the agent should read and handle.
pub async fn call_tool(State(st): State<Arc<WorkerState>>, caller: RunCaller, Json(b): Json<CallBody>) -> Json<Value> {
    let res = dispatch(&st, &caller, &b.name, b.arguments).await;
    let (text, is_error) = match res {
        Ok(v) => (if let Value::String(s) = v { s } else { v.to_string() }, false),
        Err(ApiError::BadRequest(m)) | Err(ApiError::NotFound(m)) => (m, true),
        Err(ApiError::Forbidden) => ("Not allowed for this agent.".to_owned(), true),
        Err(ApiError::Unauthorized) => ("This run is not active any more.".to_owned(), true),
        Err(ApiError::Internal(e)) => {
            tracing::error!(tool = %b.name, "tool failed: {e:#}");
            ("GuildHQ had an internal error; try again later.".to_owned(), true)
        }
    };
    Json(json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
}

fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.trim().is_empty())
}

fn required(args: &Value, key: &str) -> ApiResult<String> {
    arg_str(args, key).ok_or_else(|| ApiError::BadRequest(format!("`{key}` is required")))
}

/// Agents may change their run's task, its sub-tasks and tasks they created.
fn may_write(c: &Connection, caller: &RunCaller, task: &store::Task) -> ApiResult<()> {
    let created_by: Option<String> = c
        .query_row(
            "SELECT created_by_id FROM tasks WHERE id=?1 AND created_by_kind='agent'",
            [&task.id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let ok = task.id == caller.task_id
        || task.parent_task_id.as_deref() == Some(caller.task_id.as_str())
        || created_by.as_deref() == Some(caller.agent_id.as_str());
    if ok { Ok(()) } else { Err(ApiError::Forbidden) }
}

async fn writable_task(st: &WorkerState, caller: &RunCaller, task_id: String) -> ApiResult<store::Task> {
    let caller = caller.clone();
    db(st, move |c| {
        let task = task_or_404(c, &task_id)?;
        may_write(c, &caller, &task)?;
        Ok(task)
    })
    .await
}

async fn dispatch(st: &WorkerState, caller: &RunCaller, name: &str, args: Value) -> ApiResult<Value> {
    let task_id = arg_str(&args, "task_id").unwrap_or_else(|| caller.task_id.clone());
    match name {
        "get_task" => {
            db(st, move |c| {
                let task = task_or_404(c, &task_id)?;
                let deps = domain::dependencies(c, &task_id)?;
                let children = domain::children(c, &task_id)?;
                Ok(json!({ "task": task, "depends_on": deps, "children": children }))
            })
            .await
        }
        "get_comments" => {
            let before = args.get("before_ms").and_then(Value::as_i64).unwrap_or(i64::MAX);
            let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(20).clamp(1, 50);
            db(st, move |c| {
                task_or_404(c, &task_id)?;
                let mut q = c.prepare(
                    "SELECT author_kind, author_id, body, created_ms FROM comments WHERE task_id=?1 AND created_ms<?2
                     ORDER BY created_ms DESC, id DESC LIMIT ?3",
                )?;
                let rows: Vec<Value> = q
                    .query_map(params![task_id, before, limit], |r| {
                        Ok(
                            json!({"author_kind": r.get::<_, String>(0)?, "author_id": r.get::<_, Option<String>>(1)?,
                                  "body": r.get::<_, String>(2)?, "created_ms": r.get::<_, i64>(3)?}),
                        )
                    })?
                    .collect::<Result<_, _>>()?;
                Ok(json!(rows))
            })
            .await
        }
        "comment" => {
            let body = required(&args, "body")?;
            let task = writable_task(st, caller, task_id).await?;
            let c = api::comment_as(st, caller.actor(), task.id, body).await?;
            Ok(json!({ "comment_id": c.id }))
        }
        "set_status" => {
            let status = required(&args, "status")?;
            if !matches!(status.as_str(), "in_progress" | "in_review" | "done" | "blocked") {
                return Err(ApiError::BadRequest(
                    "agents may set in_progress, in_review, done or blocked".into(),
                ));
            }
            let task = writable_task(st, caller, task_id).await?;
            let u = TaskUpdate {
                status: Some(status),
                ..Default::default()
            };
            let t = api::update_task_as(st, caller.actor(), task.id, u).await?;
            Ok(json!({ "status": t.status }))
        }
        "create_subtask" => {
            let title = required(&args, "title")?;
            let parent_id = caller.task_id.clone();
            let assignee_name = arg_str(&args, "assignee");
            let (parent, assignee) = db(st, move |c| {
                let parent = task_or_404(c, &parent_id)?;
                let assignee = match assignee_name {
                    Some(n) => Some(
                        c.query_row("SELECT id FROM agents WHERE name=?1", [&n], |r| r.get::<_, String>(0))
                            .optional()?
                            .ok_or_else(|| ApiError::BadRequest(format!("no agent named {n:?}")))?,
                    ),
                    None => None,
                };
                Ok((parent, assignee))
            })
            .await?;
            let depends_on = args
                .get("depends_on")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let n = NewTask {
                title,
                description: arg_str(&args, "description").unwrap_or_default(),
                assignee_agent_id: assignee,
                project_id: parent.project_id.clone(),
                goal_id: parent.goal_id.clone(),
                parent_task_id: Some(parent.id.clone()),
                depends_on,
                ..Default::default()
            };
            let t = api::create_task_as(st, caller.actor(), n).await?;
            Ok(json!({ "task_id": t.id }))
        }
        "report" => {
            let text = required(&args, "text")?;
            let run = caller.run_id.clone();
            db(st, move |c| {
                c.execute("UPDATE runs SET agent_report=?2 WHERE id=?1", params![run, text])?;
                Ok(())
            })
            .await?;
            Ok(json!("Report saved; it is posted when this run ends."))
        }
        "approve" => {
            // shortcut: every prompt is denied until approvals through the inbox exist (M3 Task 3.4).
            Ok(json!(json!({"behavior": "deny", "message": "No person can approve this right now; continue without it or explain what you need in a comment."}).to_string()))
        }
        other => Err(ApiError::BadRequest(format!("unknown tool {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::claude::ClaudeCli;
    use crate::config::Limits;
    use crate::db::{COMPANY_MIGRATIONS, Db, open_memory};
    use crate::worker::scheduler::{Scheduler, SchedulerConfig};
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use std::time::Duration;
    use tower::ServiceExt;

    struct Fx {
        app: Router,
        st: Arc<WorkerState>,
        token: String,
        task: String,
        run: String,
        other_task: String,
        _dir: tempfile::TempDir,
    }

    async fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let cfg = SchedulerConfig {
            limits: Limits::default(),
            tasks_dir: dir.path().join("tasks"),
            env: vec![],
            minute: Duration::from_secs(60),
            sigint_grace: Duration::from_millis(100),
            sigterm_grace: Duration::from_millis(100),
            mcp: None,
        };
        let sched = Scheduler::new(
            Db::new(open_memory(COMPANY_MIGRATIONS).unwrap()),
            cfg,
            Arc::new(ClaudeCli {
                bin: "/nonexistent".into(),
            }),
            Arc::new(|_, _| {}),
        );
        let st = Arc::new(WorkerState {
            company: "lab".into(),
            sched,
        });
        let (token, hash) = crate::auth::new_token();
        let (task, run, other_task) = st
            .sched
            .db()
            .call(move |c| {
                let lead = store::insert_agent(c, "lead", "m", "medium", "p", &Default::default())?;
                store::insert_agent(c, "helper", "m", "medium", "p", &Default::default())?;
                let t = store::insert_simple_task(c, "main", "d", Some(&lead.id))?;
                let other = store::insert_simple_task(c, "other", "d", None)?;
                let run = store::enqueue_run(c, &lead.id, &t.id, "assignment", 1, 0)?.unwrap();
                store::mark_running(c, &run)?;
                c.execute("UPDATE runs SET token_hash=?2 WHERE id=?1", params![run, hash])?;
                Ok((t.id, run, other.id))
            })
            .await
            .unwrap();
        Fx {
            app: api::router(st.clone()),
            st,
            token,
            task,
            run,
            other_task,
            _dir: dir,
        }
    }

    async fn call(fx: &Fx, token: &str, name: &str, arguments: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri("/mcp/call")
            .header("content-type", "application/json")
            .header("authorization", format!("Run {token}"))
            .body(Body::from(json!({"name": name, "arguments": arguments}).to_string()))
            .unwrap();
        let resp = fx.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn text(v: &Value) -> String {
        v["content"][0]["text"].as_str().unwrap_or("").to_owned()
    }

    #[tokio::test]
    async fn mcp_call_requires_live_run_token() {
        let fx = fx().await;
        assert_eq!(
            call(&fx, "wrong", "get_task", json!({})).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (s, v) = call(&fx, &fx.token, "get_task", json!({})).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["isError"], false);
        assert!(text(&v).contains("\"main\""));
        let run = fx.run.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE runs SET status='finished' WHERE id=?1", [run])?))
            .await
            .unwrap();
        assert_eq!(
            call(&fx, &fx.token, "get_task", json!({})).await.0,
            StatusCode::UNAUTHORIZED,
            "token dies with the run"
        );
    }

    #[tokio::test]
    async fn agent_writes_only_its_tasks() {
        let fx = fx().await;
        let (_, v) = call(&fx, &fx.token, "comment", json!({"body": "progress"})).await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "comment",
            json!({"body": "x", "task_id": fx.other_task}),
        )
        .await;
        assert_eq!(v["isError"], true);
        let (_, v) = call(&fx, &fx.token, "get_task", json!({"task_id": fx.other_task})).await;
        assert_eq!(v["isError"], false, "reading other tasks is fine");
        let (_, v) = call(&fx, &fx.token, "set_status", json!({"status": "cancelled"})).await;
        assert_eq!(v["isError"], true, "agents cannot cancel");
        let (_, v) = call(&fx, &fx.token, "nope", json!({})).await;
        assert!(text(&v).contains("unknown tool"));
    }

    #[tokio::test]
    async fn create_subtask_wakes_assignee_and_parent_later() {
        let fx = fx().await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "create_subtask",
            json!({"title": "check disks", "assignee": "helper"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let sub: Value = serde_json::from_str(&text(&v)).unwrap();
        let sub_id = sub["task_id"].as_str().unwrap().to_owned();
        let (sid, parent) = (sub_id.clone(), fx.task.clone());
        let (sub_task, queued) = fx
            .st
            .sched
            .db()
            .call(move |c| {
                let t = store::get_task(c, &sid)?.unwrap();
                let q = store::runs_for_task(c, &sid)?
                    .into_iter()
                    .filter(|r| r.status == "queued")
                    .count();
                Ok((t, q))
            })
            .await
            .unwrap();
        assert_eq!(sub_task.parent_task_id.as_deref(), Some(parent.as_str()));
        assert_eq!(queued, 1, "the helper is woken");
        // The lead may change its sub-task.
        let (_, v) = call(
            &fx,
            &fx.token,
            "set_status",
            json!({"status": "done", "task_id": sub_id}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "create_subtask",
            json!({"title": "x", "assignee": "ghost"}),
        )
        .await;
        assert!(text(&v).contains("ghost"));
    }

    #[tokio::test]
    async fn report_and_comments_paging() {
        let fx = fx().await;
        for i in 0..5 {
            call(&fx, &fx.token, "comment", json!({"body": format!("c{i}")})).await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let (_, v) = call(&fx, &fx.token, "get_comments", json!({"limit": 2})).await;
        let page: Vec<Value> = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(
            page.iter().map(|c| c["body"].as_str().unwrap()).collect::<Vec<_>>(),
            ["c4", "c3"]
        );
        let before = page[1]["created_ms"].as_i64().unwrap();
        let (_, v) = call(&fx, &fx.token, "get_comments", json!({"limit": 2, "before_ms": before})).await;
        let page: Vec<Value> = serde_json::from_str(&text(&v)).unwrap();
        assert!(page.iter().all(|c| c["created_ms"].as_i64().unwrap() < before));
        let (_, v) = call(&fx, &fx.token, "report", json!({"text": "All disks fine."})).await;
        assert_eq!(v["isError"], false);
        let run = fx.run.clone();
        let rep: Option<String> = fx
            .st
            .sched
            .db()
            .call(move |c| Ok(c.query_row("SELECT agent_report FROM runs WHERE id=?1", [run], |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(rep.as_deref(), Some("All disks fine."));
    }
}
