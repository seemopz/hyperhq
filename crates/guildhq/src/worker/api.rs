//! The company worker's HTTP API, served on its Unix socket and reached through the front.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use super::ratelimit::MAX_PAUSE_MS;
use super::scheduler::Scheduler;
use super::store::{self, AgentConfig};
use crate::db::now_ms;
use crate::run::outcome::StopReason;

pub struct WorkerState {
    pub company: String,
    pub sched: Arc<Scheduler>,
}

pub enum ApiError {
    NotFound(String),
    BadRequest(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError::Internal(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            ApiError::NotFound(m) => (StatusCode::NOT_FOUND, m),
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApiError::Internal(e) => {
                tracing::error!("request failed: {e:#}");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, Json(json!({ "error": msg }))).into_response()
    }
}

type ApiResult<T> = Result<T, ApiError>;
type S = State<Arc<WorkerState>>;

pub fn router(state: Arc<WorkerState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/agents", post(create_agent))
        .route("/tasks", post(create_task))
        .route("/tasks/{id}", get(get_task).patch(update_task))
        .route("/tasks/{id}/comments", post(create_comment))
        .route("/tasks/{id}/runs", get(task_runs))
        .route("/runs/{id}", get(get_run))
        .route("/runs/{id}/events", get(run_events))
        .route("/runs/{id}/stop", post(stop_run))
        .route("/inbox", get(inbox))
        .route("/internal/account-pause", post(account_pause))
        .route("/internal/account-unpause", post(account_unpause))
        .with_state(state)
}

async fn health(State(st): S) -> ApiResult<Json<serde_json::Value>> {
    let (queued, running) = st
        .sched
        .db()
        .call(|c| {
            Ok((
                store::count_by_status(c, "queued")?,
                store::count_by_status(c, "running")?,
            ))
        })
        .await?;
    Ok(Json(json!({
        "company": st.company,
        "last_tick_ms": st.sched.last_tick_ms(),
        "queued": queued,
        "running": running,
        "paused_until_ms": st.sched.account.paused_until(),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewAgent {
    name: String,
    model: String,
    effort: Option<String>,
    prompt: String,
    config: Option<AgentConfig>,
}

async fn create_agent(State(st): S, Json(a): Json<NewAgent>) -> ApiResult<(StatusCode, Json<store::Agent>)> {
    if a.name.trim().is_empty() || a.model.trim().is_empty() {
        return Err(ApiError::BadRequest("name and model are required".into()));
    }
    let effort = a.effort.unwrap_or_else(|| "medium".into());
    if !matches!(effort.as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
        return Err(ApiError::BadRequest(format!("unknown effort {effort:?}")));
    }
    let agent = st
        .sched
        .db()
        .call(move |c| store::insert_agent(c, &a.name, &a.model, &effort, &a.prompt, &a.config.unwrap_or_default()))
        .await
        .map_err(|e| {
            if format!("{e:#}").contains("UNIQUE") {
                ApiError::BadRequest("an agent with this name exists".into())
            } else {
                ApiError::Internal(e)
            }
        })?;
    Ok((StatusCode::CREATED, Json(agent)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewTask {
    title: String,
    #[serde(default)]
    description: String,
    assignee_agent_id: Option<String>,
}

async fn create_task(State(st): S, Json(t): Json<NewTask>) -> ApiResult<(StatusCode, Json<store::Task>)> {
    if t.title.trim().is_empty() {
        return Err(ApiError::BadRequest("title is required".into()));
    }
    let assignee = t.assignee_agent_id.clone();
    let task = st
        .sched
        .db()
        .call(move |c| {
            if let Some(a) = &t.assignee_agent_id
                && store::get_agent(c, a)?.is_none()
            {
                return Ok(None);
            }
            Ok(Some(store::insert_task(
                c,
                &t.title,
                &t.description,
                t.assignee_agent_id.as_deref(),
            )?))
        })
        .await?
        .ok_or_else(|| ApiError::BadRequest("unknown assignee".into()))?;
    if let Some(a) = assignee {
        st.sched.enqueue(&a, &task.id, "assignment").await?;
    }
    Ok((StatusCode::CREATED, Json(task)))
}

async fn get_task(State(st): S, Path(id): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    let i = id.clone();
    let (task, comments) = st
        .sched
        .db()
        .call(move |c| Ok((store::get_task(c, &i)?, store::recent_comments(c, &i, 1000)?)))
        .await?;
    let task = task.ok_or_else(|| ApiError::NotFound(format!("task {id}")))?;
    Ok(Json(json!({ "task": task, "comments": comments })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskUpdate {
    status: Option<String>,
    assignee_agent_id: Option<String>,
}

const STATUSES: &[&str] = &["open", "in_progress", "in_review", "done", "blocked", "cancelled"];

/// Changing the assignee, or moving a task back to `open`, wakes the assignee.
async fn update_task(State(st): S, Path(id): Path<String>, Json(u): Json<TaskUpdate>) -> ApiResult<Json<store::Task>> {
    if let Some(s) = &u.status
        && !STATUSES.contains(&s.as_str())
    {
        return Err(ApiError::BadRequest(format!(
            "status must be one of {}",
            STATUSES.join(", ")
        )));
    }
    let i = id.clone();
    let res = st
        .sched
        .db()
        .call(move |c| {
            let Some(before) = store::get_task(c, &i)? else {
                return Ok(Err(format!("task {i}")));
            };
            if let Some(a) = &u.assignee_agent_id {
                if store::get_agent(c, a)?.is_none() {
                    return Ok(Err("unknown assignee".to_owned()));
                }
                c.execute(
                    "UPDATE tasks SET assignee_agent_id=?2, updated_ms=?3 WHERE id=?1",
                    rusqlite::params![i, a, now_ms()],
                )?;
            }
            if let Some(s) = &u.status {
                store::set_task_status(c, &i, s)?;
            }
            let after = store::get_task(c, &i)?.expect("task exists");
            Ok(Ok((before, after)))
        })
        .await?;
    let (before, after) = match res {
        Ok(v) => v,
        Err(m) if m.starts_with("task ") => return Err(ApiError::NotFound(m)),
        Err(m) => return Err(ApiError::BadRequest(m)),
    };
    let reassigned = after.assignee_agent_id.is_some() && after.assignee_agent_id != before.assignee_agent_id;
    // Nobody keeps working on a task that was taken away or closed.
    if reassigned {
        st.sched
            .stop_task_runs(&after.id, after.assignee_agent_id.as_deref())
            .await;
    }
    if matches!(after.status.as_str(), "done" | "cancelled") && after.status != before.status {
        st.sched.stop_task_runs(&after.id, None).await;
    }
    let reopened = after.status == "open" && before.status != "open";
    if let Some(a) = after.assignee_agent_id.as_deref().filter(|_| reassigned || reopened) {
        st.sched
            .enqueue(a, &after.id, if reassigned { "assignment" } else { "reopened" })
            .await?;
    }
    Ok(Json(after))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewComment {
    author_kind: String,
    author_id: Option<String>,
    body: String,
}

async fn create_comment(
    State(st): S,
    Path(id): Path<String>,
    Json(n): Json<NewComment>,
) -> ApiResult<(StatusCode, Json<store::Comment>)> {
    if !matches!(n.author_kind.as_str(), "human" | "agent" | "system") {
        return Err(ApiError::BadRequest(
            "author_kind must be human, agent or system".into(),
        ));
    }
    let i = id.clone();
    let (task, comment) = st
        .sched
        .db()
        .call(move |c| {
            let Some(task) = store::get_task(c, &i)? else {
                return Ok((None, None));
            };
            let comment = store::insert_comment(c, &i, &n.author_kind, n.author_id.as_deref(), &n.body)?;
            Ok((Some(task), Some(comment)))
        })
        .await?;
    let (Some(task), Some(comment)) = (task, comment) else {
        return Err(ApiError::NotFound(format!("task {id}")));
    };
    // A new comment wakes the assignee, unless the assignee wrote it (spec §6.2).
    if let Some(a) = &task.assignee_agent_id {
        let own = comment.author_kind == "agent" && comment.author_id.as_deref() == Some(a.as_str());
        if !own && !matches!(task.status.as_str(), "done" | "cancelled") {
            st.sched.enqueue(a, &task.id, "comment").await?;
        }
    }
    Ok((StatusCode::CREATED, Json(comment)))
}

async fn task_runs(State(st): S, Path(id): Path<String>) -> ApiResult<Json<Vec<store::Run>>> {
    Ok(Json(st.sched.db().call(move |c| store::runs_for_task(c, &id)).await?))
}

async fn get_run(State(st): S, Path(id): Path<String>) -> ApiResult<Json<store::Run>> {
    let i = id.clone();
    st.sched
        .db()
        .call(move |c| store::get_run(c, &i))
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound(format!("run {id}")))
}

#[derive(Deserialize)]
struct EventsQuery {
    after: Option<i64>,
    limit: Option<i64>,
}

async fn run_events(
    State(st): S,
    Path(id): Path<String>,
    Query(q): Query<EventsQuery>,
) -> ApiResult<Json<Vec<store::RunEvent>>> {
    let (after, limit) = (q.after.unwrap_or(-1), q.limit.unwrap_or(500).clamp(1, 5000));
    Ok(Json(
        st.sched
            .db()
            .call(move |c| store::events_after(c, &id, after, limit))
            .await?,
    ))
}

async fn stop_run(State(st): S, Path(id): Path<String>) -> ApiResult<StatusCode> {
    if st.sched.stop_run(&id, StopReason::User).await {
        Ok(StatusCode::ACCEPTED)
    } else {
        Err(ApiError::NotFound(format!("no running run {id}")))
    }
}

async fn inbox(State(st): S) -> ApiResult<Json<Vec<store::InboxItem>>> {
    Ok(Json(st.sched.db().call(|c| store::open_inbox(c)).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pause {
    until_ms: i64,
}

async fn account_pause(State(st): S, Json(p): Json<Pause>) -> StatusCode {
    let now = now_ms();
    if p.until_ms > now {
        st.sched.account.pause_until(p.until_ms.min(now + MAX_PAUSE_MS));
    }
    StatusCode::NO_CONTENT
}

async fn account_unpause(State(st): S) -> StatusCode {
    st.sched.account.clear();
    st.sched.poke();
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::claude::ClaudeCli;
    use crate::config::Limits;
    use crate::db::{COMPANY_MIGRATIONS, Db, open_memory};
    use crate::worker::scheduler::SchedulerConfig;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use std::time::Duration;
    use tower::ServiceExt;

    fn app() -> (Router, Arc<WorkerState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = SchedulerConfig {
            limits: Limits::default(),
            tasks_dir: dir.path().join("tasks"),
            env: vec![],
            minute: Duration::from_secs(60),
            sigint_grace: Duration::from_millis(100),
            sigterm_grace: Duration::from_millis(100),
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
        (router(st.clone()), st, dir)
    }

    async fn call(app: &Router, method: &str, uri: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(if method == "GET" {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    async fn queued(st: &WorkerState) -> i64 {
        st.sched
            .db()
            .call(|c| store::count_by_status(c, "queued"))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn create_task_with_assignee_enqueues_run() {
        let (app, st, _d) = app();
        let (s, agent) = call(
            &app,
            "POST",
            "/agents",
            json!({"name":"a","model":"fake:success","prompt":"p"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let (s, task) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title":"t","assignee_agent_id": agent["id"]}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(task["status"], "open");
        assert_eq!(queued(&st).await, 1);
        let (s, _) = call(&app, "POST", "/tasks", json!({"title":"t","assignee_agent_id":"nope"})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn comment_by_assignee_does_not_wake_itself() {
        let (app, st, _d) = app();
        let (_, agent) = call(&app, "POST", "/agents", json!({"name":"a","model":"m","prompt":"p"})).await;
        let (_, task) = call(&app, "POST", "/tasks", json!({"title":"t"})).await;
        let id = agent["id"].as_str().unwrap();
        st.sched
            .db()
            .call({
                let (t, a) = (task["id"].as_str().unwrap().to_owned(), id.to_owned());
                move |c| Ok(c.execute("UPDATE tasks SET assignee_agent_id=?2 WHERE id=?1", [t, a])?)
            })
            .await
            .unwrap();
        let uri = format!("/tasks/{}/comments", task["id"].as_str().unwrap());
        let (s, _) = call(
            &app,
            "POST",
            &uri,
            json!({"author_kind":"agent","author_id":id,"body":"progress"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(queued(&st).await, 0);
        call(&app, "POST", &uri, json!({"author_kind":"human","body":"please also"})).await;
        assert_eq!(queued(&st).await, 1);
    }

    #[tokio::test]
    async fn update_assigns_and_reopens() {
        let (app, st, _d) = app();
        let (_, agent) = call(&app, "POST", "/agents", json!({"name":"a","model":"m","prompt":"p"})).await;
        let (_, task) = call(&app, "POST", "/tasks", json!({"title":"t"})).await;
        let uri = format!("/tasks/{}", task["id"].as_str().unwrap());
        assert_eq!(
            call(&app, "PATCH", &uri, json!({"status":"weird"})).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "PATCH", &uri, json!({"assignee_agent_id":"nope"})).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "PATCH", "/tasks/nope", json!({"status":"open"})).await.0,
            StatusCode::NOT_FOUND
        );
        let (s, t) = call(&app, "PATCH", &uri, json!({"assignee_agent_id": agent["id"]})).await;
        assert_eq!(
            (s, t["assignee_agent_id"].clone()),
            (StatusCode::OK, agent["id"].clone())
        );
        assert_eq!(queued(&st).await, 1);
        st.sched
            .db()
            .call(|c| Ok(c.execute("UPDATE runs SET status='finished'", [])?))
            .await
            .unwrap();
        call(&app, "PATCH", &uri, json!({"status":"blocked"})).await;
        assert_eq!(queued(&st).await, 0, "blocking wakes nobody");
        call(&app, "PATCH", &uri, json!({"status":"open"})).await;
        assert_eq!(queued(&st).await, 1, "unblocking wakes the assignee");
    }

    #[tokio::test]
    async fn unknown_task_is_404() {
        let (app, _st, _d) = app();
        assert_eq!(
            call(&app, "GET", "/tasks/nope", json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(
                &app,
                "POST",
                "/tasks/nope/comments",
                json!({"author_kind":"human","body":"x"})
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "POST", "/runs/nope/stop", json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn rejects_bad_input() {
        let (app, _st, _d) = app();
        assert_eq!(
            call(&app, "POST", "/agents", json!({"name":"","model":"m","prompt":"p"}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(
                &app,
                "POST",
                "/agents",
                json!({"name":"a","model":"m","prompt":"p","effort":"huge"})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        call(&app, "POST", "/agents", json!({"name":"a","model":"m","prompt":"p"})).await;
        assert_eq!(
            call(&app, "POST", "/agents", json!({"name":"a","model":"m","prompt":"p"}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "POST", "/tasks", json!({"title":"t","extra":1})).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[tokio::test]
    async fn health_reports_queue_and_pause() {
        let (app, st, _d) = app();
        let until = now_ms() + 60_000;
        assert_eq!(
            call(&app, "POST", "/internal/account-pause", json!({"until_ms": until}))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        let (s, h) = call(&app, "GET", "/health", json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h["company"], "lab");
        assert_eq!(h["paused_until_ms"], until);
        assert!(st.sched.account.is_paused(now_ms()));
    }
}
