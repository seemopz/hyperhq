//! The company worker's HTTP API, served on its Unix socket and reached through the front.
//!
//! The front authenticates; this API authorises (roles and project rights live in the company
//! database) and writes the audit log in the same transaction as each change.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, Query, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;

use super::agents;
use super::audit;
use super::authz::{self, Actor, ActorKind, Object, Permission, ProjectRight, Role, visible};
use super::departments::{self, DepartmentFields};
use super::domain::{self, GoalFields, ProjectFields};
use super::project_removal::{self, Contents, Refused};
use super::runners;
use super::scheduler::Scheduler;
use super::store::{self, AgentConfig, NewTask, PRIORITIES};
use crate::db::now_ms;
use crate::run::outcome::StopReason;

pub struct WorkerState {
    pub company: String,
    pub sched: Arc<Scheduler>,
    /// sha256 of the front's secret, learned from the front; identity headers need the secret.
    pub front_hash: std::sync::RwLock<Option<String>>,
    /// How long a `request_sudo` call waits (tests shorten it).
    pub sudo_wait: std::time::Duration,
}

impl WorkerState {
    pub fn new(company: impl Into<String>, sched: Arc<Scheduler>) -> Self {
        WorkerState {
            company: company.into(),
            sched,
            front_hash: std::sync::RwLock::new(None),
            sudo_wait: super::sudo::WAIT,
        }
    }

    pub fn set_front_hash(&self, hash: Option<String>) {
        *self.front_hash.write().unwrap_or_else(|p| p.into_inner()) = hash;
    }

    /// True if `secret` is the front's. Agents share the worker's OS user and can reach this
    /// socket, so a bare `x-hyperhq-user-id` header proves nothing.
    pub(crate) fn is_front_secret(&self, secret: Option<&str>) -> bool {
        let expected = self.front_hash.read().unwrap_or_else(|p| p.into_inner()).clone();
        match (expected, secret) {
            (Some(h), Some(s)) => crate::auth::sha256_hex(s) == h,
            _ => false,
        }
    }
}

#[derive(Debug)]
pub enum ApiError {
    Unauthorized,
    Forbidden,
    NotFound(String),
    BadRequest(String),
    /// The change was based on stale data (409).
    Conflict(String),
    /// Asked again too soon (429), with the seconds until it is accepted (`Retry-After`).
    TooManyRequests(String, u64),
    /// The request body is over the limit (413).
    TooLarge(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError::Internal(e)
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        ApiError::Internal(e.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            ApiError::Unauthorized => (StatusCode::UNAUTHORIZED, "who is asking? (missing identity)".to_owned()),
            ApiError::Forbidden => (StatusCode::FORBIDDEN, "not allowed".to_owned()),
            ApiError::NotFound(m) => (StatusCode::NOT_FOUND, m),
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApiError::Conflict(m) => (StatusCode::CONFLICT, m),
            ApiError::TooLarge(m) => (StatusCode::PAYLOAD_TOO_LARGE, m),
            ApiError::TooManyRequests(m, secs) => {
                let retry = [(axum::http::header::RETRY_AFTER, secs.to_string())];
                return (StatusCode::TOO_MANY_REQUESTS, retry, Json(json!({ "error": m }))).into_response();
            }
            ApiError::Internal(e) => {
                tracing::error!("request failed: {e:#}");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_owned())
            }
        };
        (status, Json(json!({ "error": msg }))).into_response()
    }
}

pub(crate) type ApiResult<T> = Result<T, ApiError>;
type S = State<Arc<WorkerState>>;

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

/// Runs `f` on the database (blocking pool) and flattens the two error layers.
pub(crate) async fn db<T: Send + 'static>(
    st: &WorkerState,
    f: impl FnOnce(&mut Connection) -> ApiResult<T> + Send + 'static,
) -> ApiResult<T> {
    st.sched.db().call(move |c| Ok(f(c))).await?
}

/// The caller, from the identity headers the front sets. Only the front can reach this socket.
impl FromRequestParts<Arc<WorkerState>> for Actor {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &Arc<WorkerState>) -> Result<Self, Self::Rejection> {
        let header = |k: &str| parts.headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_owned);
        if let Some(token) = header("authorization").and_then(|v| v.strip_prefix("Bearer ").map(str::to_owned)) {
            let hash = crate::auth::sha256_hex(&token);
            let key = db(st, move |c| {
                let row: Option<(String, String, String)> = c
                    .query_row(
                        "SELECT id, name, scopes FROM service_keys WHERE token_hash=?1 AND revoked_ms IS NULL",
                        [&hash],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                if let Some((id, ..)) = &row {
                    c.execute(
                        "UPDATE service_keys SET last_used_ms=?2 WHERE id=?1",
                        params![id, now_ms()],
                    )?;
                }
                Ok(row)
            })
            .await?;
            let (id, name, scopes) = key.ok_or(ApiError::Unauthorized)?;
            let scopes: Vec<String> = serde_json::from_str(&scopes).unwrap_or_default();
            return Ok(Actor {
                kind: ActorKind::ServiceKey,
                id,
                name,
                role: None,
                scopes,
            });
        }
        let Some(user_id) = header("x-hyperhq-user-id") else {
            return Err(ApiError::Unauthorized);
        };
        if !st.is_front_secret(header("x-hyperhq-front").as_deref()) {
            return Err(ApiError::Unauthorized);
        }
        let name = header("x-hyperhq-user-name").unwrap_or_default();
        let instance_admin = header("x-hyperhq-instance-admin").as_deref() == Some("1");
        let uid = user_id.clone();
        let role = db(st, move |c| Ok(authz::member_role(c, &uid)?)).await?;
        let role = if instance_admin { Some(Role::Admin) } else { role };
        Ok(Actor {
            kind: ActorKind::Human,
            id: user_id,
            name,
            role,
            scopes: vec![],
        })
    }
}

/// Checks `p` for the actor, using the actor's right on `project` when given.
fn check(c: &Connection, actor: &Actor, p: Permission, project: Option<&str>) -> ApiResult<()> {
    let right: Option<ProjectRight> = match (actor.kind, project) {
        (ActorKind::Human, Some(pid)) => authz::project_right(c, &actor.id, pid)?,
        _ => None,
    };
    if actor.can(p, right) {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

pub(crate) fn task_or_404(c: &Connection, id: &str) -> ApiResult<store::Task> {
    store::get_task(c, id)?.ok_or_else(|| ApiError::NotFound(format!("task {id}")))
}

/// Every read asks `authz::visible`. What the caller may not see does not exist for them.
pub(crate) fn see(actor: &Actor, object: &Object) -> ApiResult<()> {
    if visible(actor, object) {
        Ok(())
    } else {
        Err(ApiError::NotFound("not found".into()))
    }
}

/// The task, for reading.
pub(crate) fn seen_task(c: &Connection, actor: &Actor, id: &str) -> ApiResult<store::Task> {
    let task = task_or_404(c, id)?;
    see(actor, &Object::task(&task))?;
    Ok(task)
}

/// Routes a service key may use, with the scope each needs. Every other route is people-only.
const KEY_ROUTES: &[(&str, &str, &str)] = &[
    ("GET", "/tasks", "tasks:read"),
    ("GET", "/tasks/{id}", "tasks:read"),
    ("GET", "/projects", "tasks:read"),
    ("POST", "/tasks", "tasks:write"),
    ("PATCH", "/tasks/{id}", "tasks:write"),
    ("POST", "/tasks/{id}/comments", "comments:write"),
    ("GET", "/agents", "agents:read"),
    ("GET", "/tasks/{id}/runs", "runs:read"),
    ("GET", "/runs/{id}", "runs:read"),
    ("GET", "/runs/{id}/events", "runs:read"),
];

async fn key_scopes(
    State(st): S,
    matched: axum::extract::MatchedPath,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some(token) = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_owned)
    else {
        return next.run(req).await;
    };
    let need = KEY_ROUTES
        .iter()
        .find(|(m, p, _)| *m == req.method().as_str() && *p == matched.as_str())
        .map(|(_, _, scope)| *scope);
    let Some(need) = need else {
        return ApiError::Forbidden.into_response();
    };
    let hash = crate::auth::sha256_hex(&token);
    let scopes = db(&st, move |c| {
        Ok(c.query_row(
            "SELECT scopes FROM service_keys WHERE token_hash=?1 AND revoked_ms IS NULL",
            [hash],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
    })
    .await;
    match scopes {
        Ok(Some(s))
            if serde_json::from_str::<Vec<String>>(&s)
                .unwrap_or_default()
                .iter()
                .any(|x| x == need) =>
        {
            next.run(req).await
        }
        Ok(Some(_)) => ApiError::Forbidden.into_response(),
        Ok(None) => ApiError::Unauthorized.into_response(),
        Err(e) => e.into_response(),
    }
}

/// The agents' socket: HyperHQ's tools only, nothing of the people API.
pub fn mcp_router(state: Arc<WorkerState>) -> Router {
    Router::new()
        .route("/mcp/tools", get(super::mcp::list_tools))
        .route("/mcp/call", post(super::mcp::call_tool))
        .route("/mcp/ack", post(super::mcp::confirm_result))
        .with_state(state)
}

pub fn router(state: Arc<WorkerState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/me", get(me))
        .route("/members", get(list_members))
        .route(
            "/members/{user_id}",
            put(set_member).patch(patch_member).delete(remove_member),
        )
        .route("/members/{user_id}/sync", put(sync_member))
        .route("/departments", get(list_departments).post(create_department))
        .route(
            "/departments/{id}",
            axum::routing::patch(update_department).delete(delete_department),
        )
        .route(
            "/departments/{id}/members/{user_id}",
            put(add_department_member).delete(remove_department_member),
        )
        .route("/departments/{id}/merge", post(merge_department))
        .route("/credentials", get(get_credentials).post(create_credential))
        .route("/credentials/order", put(order_credentials))
        .route(
            "/credentials/{id}",
            axum::routing::patch(patch_credential).delete(delete_credential),
        )
        .route("/credentials/{id}/reset", post(reset_credential))
        .route("/grants", get(list_grants))
        .route(
            "/grants/{scope}/{scope_id}/{kind}/{name}",
            put(put_grant).delete(delete_grant),
        )
        .route("/projects", get(list_projects).post(create_project))
        .route(
            "/projects/{id}",
            get(get_project).patch(update_project).delete(delete_project),
        )
        .route(
            "/projects/{id}/archive",
            post(archive_project).delete(unarchive_project),
        )
        .route("/projects/{id}/rights", get(list_project_rights))
        .route(
            "/projects/{id}/rights/{user_id}",
            put(set_project_right).delete(remove_project_right),
        )
        .route("/mission", get(get_mission).put(set_mission))
        .route("/goals", get(list_goals).post(create_goal))
        .route("/goals/{id}", axum::routing::patch(update_goal))
        .route("/agents", get(list_agents).post(create_agent))
        .route("/agents/import", post(import_agent))
        .route("/agents/from-template", post(agent_from_template))
        .route("/templates", get(list_templates))
        .route(
            "/templates/sources",
            get(list_template_sources).post(add_template_source),
        )
        .route("/templates/sources/{id}", put(pin_template_source))
        .route("/templates/sources/{id}/preview", post(preview_template_source))
        .route("/templates/sources/{id}/file", get(get_template))
        .route("/templates/sources/{id}/personal", put(approve_template))
        .route("/agents/{id}", get(get_agent).patch(patch_agent))
        .route("/agents/{id}/agent.md", get(get_agent_md).put(put_agent_md))
        .route("/agents/{id}/doc", get(get_agent_doc).put(put_agent_doc))
        .route("/agents/{id}/revisions", get(agent_revisions))
        .route("/agents/{id}/memory", get(list_memory))
        .route("/agents/{id}/memory/{file}", get(read_memory).put(write_memory))
        .route("/agents/{id}/revisions/{rev}/restore", post(restore_revision))
        .route("/tasks", get(list_tasks).post(create_task))
        .route("/tasks/{id}", get(get_task).patch(update_task))
        .route("/tasks/read", post(mark_tasks_read))
        .route("/tasks/{id}/comments", post(create_comment))
        .route("/tasks/{id}/release", post(release_task))
        .route("/tasks/{id}/handover", post(handover_task))
        .route("/search", get(search))
        .route("/settings", get(get_settings))
        .route("/documents", get(list_documents).post(create_document))
        .route("/documents/{id}", get(get_document).put(update_document))
        .route("/documents/{id}/revisions", get(document_revisions))
        .route("/documents/{id}/revisions/{rev}", get(document_revision))
        .route("/documents/{id}/comments", post(comment_document))
        .route("/documents/{id}/comments/{cid}/resolve", post(resolve_document_comment))
        .route("/tasks/{id}/documents", post(attach_document))
        .route("/tasks/{id}/documents/{doc}", axum::routing::delete(detach_document))
        .route("/settings/{key}", put(put_setting))
        .route(
            "/projects/{id}/settings/{key}",
            axum::routing::delete(delete_project_setting),
        )
        .route("/tasks/{id}/dependencies", post(add_dependency))
        .route(
            "/tasks/{id}/dependencies/{dep}",
            axum::routing::delete(remove_dependency),
        )
        .route("/tasks/{id}/runs", get(task_runs))
        .route("/tasks/{id}/artifacts", get(list_artifacts))
        .route("/tasks/{id}/artifacts/{*path}", get(get_artifact))
        .route("/tasks/{id}/files", get(list_task_files))
        .route(
            "/tasks/{id}/files/{name}",
            get(get_task_file)
                .put(put_task_file)
                .delete(delete_task_file)
                .layer(DefaultBodyLimit::max(super::files::MAX_FILE)),
        )
        .route("/tasks/{id}/start", post(start_task))
        .route("/live", get(live_runs))
        .route("/queue", get(queued_runs))
        .route("/timeline", get(timeline))
        .route("/runs/{id}", get(get_run))
        .route("/runs/{id}/events", get(run_events))
        .route("/runs/{id}/stop", post(stop_run))
        .route("/inbox", get(inbox))
        .route("/inbox/{id}/dismiss", post(dismiss_inbox))
        .route("/approvals", get(list_approvals))
        .route("/approvals/{id}/decide", post(decide_approval))
        .route("/proposals", get(list_proposals))
        .route("/plans", get(list_plans))
        .route("/plans/{id}/decide", post(decide_plan))
        .route("/proposals/{id}/decide", post(decide_proposal))
        .route("/audit", get(audit_log))
        .route("/usage", get(usage_report))
        .route("/chats", get(list_chats).post(create_chat))
        .route("/chats/{id}", get(get_chat))
        .route("/chats/{id}/messages", post(post_chat_message))
        .route("/chats/{id}/close", post(close_chat))
        .route("/chats/{id}/task", post(chat_task))
        .route("/notes", get(list_notes).post(create_note))
        .route("/notes/{id}", get(get_note).patch(update_note).delete(delete_note))
        .route("/notes/{id}/task", post(note_task))
        .route("/routines", get(list_routines).post(create_routine))
        .route(
            "/routines/{id}",
            axum::routing::patch(update_routine).delete(delete_routine),
        )
        .route("/routines/{id}/fire", post(fire_routine))
        .route("/routines/{id}/webhook", post(enable_webhook).delete(disable_webhook))
        .route("/internal/routines/{id}/webhook", post(webhook_fire))
        .route("/budgets/{scope}/{id}", put(set_budget).delete(delete_budget))
        .route(
            "/nextcloud",
            get(get_nextcloud).put(put_nextcloud).delete(delete_nextcloud),
        )
        .route("/nextcloud/sync", post(sync_nextcloud))
        .route("/nextcloud/folders", put(put_nextcloud_folder))
        .route("/projects/{id}/deck", put(put_deck_board).delete(delete_deck_board))
        .route("/gates", get(list_gates))
        .route("/gates/{name}", put(put_gate).delete(delete_gate))
        .route("/gate-requests", get(list_gate_requests))
        .route("/gate-requests/{id}/decide", post(decide_gate_request))
        .route("/mails", get(list_mails))
        .route("/mails/{id}/decide", post(decide_mail))
        .route("/skills", get(list_skills))
        .route("/skills/{name}", get(get_skill).put(put_skill).delete(delete_skill))
        .route("/connectors", get(list_connectors))
        .route("/connectors/{name}", put(put_connector).delete(delete_connector))
        .route("/hosts", get(list_hosts))
        .route("/hosts/{name}", put(put_host).delete(delete_host))
        .route("/hosts/{name}/key", post(host_key))
        .route("/runners", get(list_runners).post(create_runner))
        .route(
            "/runners/{name}",
            axum::routing::patch(patch_runner).delete(delete_runner),
        )
        .route("/runners/{name}/code", post(runner_code))
        .route("/runner/pair", post(runner_pair))
        .route("/runner/cli", post(runner_cli))
        .route("/runner/poll", post(runner_poll))
        .route("/runner/root/poll", post(root_poll))
        .route("/runner/root/commands/{id}/result", post(root_result))
        .route("/runner/jobs/{run}", post(runner_job))
        .route(
            "/runner/runs/{run}/events",
            post(runner_events).layer(DefaultBodyLimit::max(RUNNER_BODY)),
        )
        .route("/runner/runs/{run}/exit", post(runner_exit))
        .route(
            "/runner/runs/{run}/files/{kind}/{*path}",
            put(runner_upload).layer(DefaultBodyLimit::max(RUNNER_BODY)),
        )
        .route("/secrets", get(list_secrets))
        .route("/secrets/{name}", put(put_secret).delete(delete_secret))
        .route("/service-keys", get(list_keys).post(create_key))
        .route("/service-keys/{id}/revoke", post(revoke_key))
        .route_layer(axum::middleware::from_fn_with_state(state.clone(), key_scopes))
        .with_state(state)
}

async fn health(State(st): S) -> ApiResult<Json<serde_json::Value>> {
    let (queued, running) = db(&st, |c| {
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
        "front_linked": st.front_hash.read().map(|h| h.is_some()).unwrap_or(false),
        "sandbox": if st.sched.sandboxed() { "bwrap" } else { "off" },
        "last_snapshot_ms": crate::db::newest_snapshot_ms(&st.sched.layout().company_dir.join("snapshots"), "company"),
    })))
}

async fn me(State(st): S, actor: Actor) -> ApiResult<Json<serde_json::Value>> {
    let role = actor.role.ok_or(ApiError::Forbidden)?;
    db(&st, move |c| {
        Ok(Json(json!({ "user_id": actor.id, "name": actor.name, "role": role,
            "departments": departments::of_user(c, &actor.id)?, "leads": departments::led_by(c, &actor.id)? })))
    })
    .await
}

// ---- members and rights -------------------------------------------------------------------

async fn list_members(State(st): S, actor: Actor) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut s = c.prepare("SELECT user_id, name, role, reports_to FROM members ORDER BY name")?;
        let rows: Vec<serde_json::Value> = s
            .query_map([], |r| {
                Ok(json!({"user_id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "role": r.get::<_, String>(2)?,
                          "reports_to": r.get::<_, Option<String>>(3)?}))
            })?
            .collect::<Result<_, _>>()?;
        Ok(Json(json!(rows)))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberBody {
    name: String,
    role: Role,
    /// The member's team lead (a user id); approves agents' tasks for them.
    reports_to: Option<String>,
}

async fn set_member(
    State(st): S,
    actor: Actor,
    Path(user_id): Path<String>,
    Json(b): Json<MemberBody>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let role = serde_json::to_value(b.role).map_err(anyhow::Error::from)?;
        if let Some(lead) = b.reports_to.as_deref() {
            let member: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM members WHERE user_id=?1)", [lead], |r| {
                r.get(0)
            })?;
            if !member || lead == user_id {
                return Err(bad("the team lead must be another member of this company"));
            }
        }
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO members(user_id, name, role, created_ms, reports_to) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(user_id) DO UPDATE SET name=?2, role=?3, reports_to=?5",
            params![user_id, b.name, role.as_str(), now_ms(), b.reports_to],
        )?;
        departments::join_default(&tx, &user_id)?;
        audit::record(
            &tx,
            actor.who(),
            "member.set",
            &user_id,
            &json!({"name": b.name, "role": role}),
        )?;
        flag_stranded_tasks(&tx, &user_id)?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberPatch {
    role: Option<Role>,
    /// A user id; "" removes the team lead.
    reports_to: Option<String>,
}

/// Changes only the fields sent, so two admins changing different fields do not undo each other.
async fn patch_member(
    State(st): S,
    actor: Actor,
    Path(user_id): Path<String>,
    Json(b): Json<MemberPatch>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let role = b
            .role
            .map(|r| serde_json::to_value(r).map_err(anyhow::Error::from))
            .transpose()?;
        if let Some(lead) = b.reports_to.as_deref().filter(|l| !l.is_empty()) {
            let member: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM members WHERE user_id=?1)", [lead], |r| {
                r.get(0)
            })?;
            if !member || lead == user_id {
                return Err(bad("the team lead must be another member of this company"));
            }
        }
        let tx = c.transaction()?;
        let n = tx.execute(
            "UPDATE members SET role=COALESCE(?2, role),
                reports_to=CASE WHEN ?3 IS NULL THEN reports_to ELSE NULLIF(?3, '') END
             WHERE user_id=?1",
            params![user_id, role.as_ref().and_then(|r| r.as_str()), b.reports_to],
        )?;
        if n == 0 {
            return Err(ApiError::NotFound(format!("member {user_id}")));
        }
        audit::record(
            &tx,
            actor.who(),
            "member.set",
            &user_id,
            &json!({"role": role, "reports_to": b.reports_to}),
        )?;
        flag_stranded_tasks(&tx, &user_id)?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberSync {
    name: String,
    role: Option<Role>,
}

/// Membership decided by the directory (LDAP): sets the role and keeps the team lead, or ends the
/// membership. Only company managers (the front's LDAP sync acts as one) may call it.
async fn sync_member(
    State(st): S,
    actor: Actor,
    Path(user_id): Path<String>,
    Json(b): Json<MemberSync>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        match b.role {
            Some(role) => {
                let role = serde_json::to_value(role).map_err(anyhow::Error::from)?;
                tx.execute(
                    "INSERT INTO members(user_id, name, role, created_ms) VALUES(?1, ?2, ?3, ?4)
                     ON CONFLICT(user_id) DO UPDATE SET name=?2, role=?3",
                    params![user_id, b.name, role.as_str(), now_ms()],
                )?;
                departments::join_default(&tx, &user_id)?;
                flag_stranded_tasks(&tx, &user_id)?;
            }
            None => {
                tx.execute("DELETE FROM members WHERE user_id=?1", [&user_id])?;
                tx.execute("DELETE FROM project_rights WHERE user_id=?1", [&user_id])?;
                tx.execute("UPDATE members SET reports_to=NULL WHERE reports_to=?1", [&user_id])?;
                member_left(&tx, &user_id)?;
            }
        }
        audit::record(&tx, actor.who(), "member.sync", &user_id, &json!({"role": b.role}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// Someone left the company: their personal agents stop, their notices go, and the admins learn
/// which of their tasks need a new assignee.
fn member_left(c: &Connection, user: &str) -> ApiResult<()> {
    departments::forget_user(c, user)?;
    let agents = c.execute("UPDATE agents SET paused=1 WHERE owner_user_id=?1 AND paused=0", [user])?;
    c.execute(
        "UPDATE inbox SET resolved_ms=?2 WHERE user_id=?1 AND resolved_ms IS NULL",
        params![user, now_ms()],
    )?;
    let tasks: i64 = c.query_row(
        "SELECT COUNT(*) FROM tasks WHERE assignee_user_id=?1 AND status NOT IN ('done', 'cancelled')",
        [user],
        |r| r.get(0),
    )?;
    if tasks > 0 || agents > 0 {
        let msg = format!(
            "A member left: {tasks} open task(s) are still assigned to them, and {agents} personal agent(s) were paused. Search the board for their tasks to reassign them."
        );
        store::upsert_inbox(c, "member_left", None, None, &msg)?;
    }
    Ok(())
}

/// After a person's rights changed: each open task of theirs in a place they may no longer work
/// goes to the admins' inbox once, to be reassigned. The task stays assigned until then; the item
/// goes away by itself when the rights come back.
fn flag_stranded_tasks(c: &Connection, user: &str) -> ApiResult<()> {
    let tasks: Vec<(String, String, Option<String>, bool)> = c
        .prepare(
            "SELECT id, title, project_id, EXISTS(SELECT 1 FROM inbox i WHERE i.task_id=tasks.id
               AND i.kind='assignee_without_rights' AND i.resolved_ms IS NULL)
             FROM tasks WHERE assignee_user_id=?1 AND status NOT IN ('done', 'cancelled')",
        )?
        .query_map([user], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (id, title, project, flagged) in tasks {
        match (may_take_tasks(c, user, project.as_deref())?, flagged) {
            (false, false) => {
                let msg = format!("{title}: its assignee may no longer work on tasks here; reassign it.");
                store::upsert_inbox(c, "assignee_without_rights", Some(&id), None, &msg)?;
            }
            (true, true) => {
                c.execute(
                    "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='assignee_without_rights' AND resolved_ms IS NULL",
                    params![id, now_ms()],
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

async fn remove_member(State(st): S, actor: Actor, Path(user_id): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        let n = tx.execute("DELETE FROM members WHERE user_id=?1", [&user_id])?;
        tx.execute("DELETE FROM project_rights WHERE user_id=?1", [&user_id])?;
        tx.execute("UPDATE members SET reports_to=NULL WHERE reports_to=?1", [&user_id])?;
        if n == 0 {
            return Err(ApiError::NotFound(format!("member {user_id}")));
        }
        member_left(&tx, &user_id)?;
        audit::record(&tx, actor.who(), "member.remove", &user_id, &json!({}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ---- departments (org model spec §4) --------------------------------------------------------

/// A department's lead runs it day to day; admins can do the same everywhere.
fn check_leads(c: &Connection, actor: &Actor, department: &str) -> ApiResult<()> {
    if actor.kind == ActorKind::Human && departments::leads(c, &actor.id, department)? {
        return Ok(());
    }
    check(c, actor, Permission::ManageCompany, None)
}

fn department_or_404(c: &Connection, id: &str) -> ApiResult<departments::Department> {
    departments::get(c, id)?.ok_or_else(|| ApiError::NotFound(format!("department {id}")))
}

async fn list_departments(State(st): S, actor: Actor) -> ApiResult<Json<Vec<departments::Department>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut all = departments::list(c)?;
        all.retain(|d| visible(&actor, &Object::Department(&d.id)));
        Ok(Json(all))
    })
    .await
}

async fn create_department(
    State(st): S,
    actor: Actor,
    Json(f): Json<DepartmentFields>,
) -> ApiResult<(StatusCode, Json<departments::Department>)> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        let d = departments::save(&tx, None, &f).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(&tx, actor.who(), "department.create", &d.id, &json!({"name": d.name}))?;
        tx.commit()?;
        Ok((StatusCode::CREATED, Json(d)))
    })
    .await
}

async fn update_department(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(f): Json<DepartmentFields>,
) -> ApiResult<Json<departments::Department>> {
    let d = db(&st, move |c| {
        department_or_404(c, &id)?;
        check_leads(c, &actor, &id)?;
        // Who leads a department and how many runs it may hold are the company's call.
        if f.lead_user_id.is_some() || f.lead_agent_id.is_some() || f.run_limit.is_some() {
            check(c, &actor, Permission::ManageCompany, None)?;
        }
        let tx = c.transaction()?;
        let d = departments::save(&tx, Some(&id), &f).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(
            &tx,
            actor.who(),
            "department.update",
            &id,
            &json!({"name": f.name, "lead_user": f.lead_user_id, "lead_agent": f.lead_agent_id, "run_limit": f.run_limit}),
        )?;
        tx.commit()?;
        Ok(Json(d))
    })
    .await?;
    // A higher limit lets waiting runs start.
    st.sched.poke();
    Ok(d)
}

async fn delete_department(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        department_or_404(c, &id)?;
        let tx = c.transaction()?;
        departments::delete(&tx, &id).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(&tx, actor.who(), "department.delete", &id, &json!({}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeInto {
    into: String,
}

async fn merge_department(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(m): Json<MergeInto>,
) -> ApiResult<StatusCode> {
    let wakes = db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        department_or_404(c, &id)?;
        let tx = c.transaction()?;
        let waiting: Vec<String> = tx
            .prepare(
                "SELECT id FROM tasks WHERE department_id=?1 AND triage=1 AND status NOT IN ('done', 'cancelled')",
            )?
            .query_map([&id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        departments::merge(&tx, &id, &m.into).map_err(|e| bad(format!("{e:#}")))?;
        // What waited in the old inbox now waits in the new one: its lead hears of it.
        let mut wakes = Vec::new();
        for t in waiting {
            tx.execute(
                "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='handover' AND resolved_ms IS NULL",
                params![t, now_ms()],
            )?;
            if let Some(lead) = announce_triage(&tx, &task_or_404(&tx, &t)?)? {
                wakes.push((lead, t));
            }
        }
        audit::record(&tx, actor.who(), "department.merge", &id, &json!({"into": m.into}))?;
        tx.commit()?;
        Ok(wakes)
    })
    .await?;
    for (lead, task) in wakes {
        st.sched.enqueue(&lead, &task, "triage").await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn add_department_member(
    State(st): S,
    actor: Actor,
    Path((id, user_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        department_or_404(c, &id)?;
        check_leads(c, &actor, &id)?;
        if authz::member_role(c, &user_id)?.is_none() {
            return Err(bad("the person is not a member of this company"));
        }
        let tx = c.transaction()?;
        departments::add_member(&tx, &id, &user_id)?;
        audit::record(
            &tx,
            actor.who(),
            "department.member.add",
            &id,
            &json!({"user": user_id}),
        )?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn remove_department_member(
    State(st): S,
    actor: Actor,
    Path((id, user_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        department_or_404(c, &id)?;
        check_leads(c, &actor, &id)?;
        let tx = c.transaction()?;
        tx.execute(
            "DELETE FROM department_members WHERE department_id=?1 AND user_id=?2",
            params![id, user_id],
        )?;
        audit::record(
            &tx,
            actor.who(),
            "department.member.remove",
            &id,
            &json!({"user": user_id}),
        )?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ---- projects, mission, goals ---------------------------------------------------------------

async fn list_projects(State(st): S, actor: Actor) -> ApiResult<Json<Vec<domain::Project>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut all = domain::list_projects(c)?;
        all.retain(|p| visible(&actor, &Object::Project(&p.id)));
        Ok(Json(all))
    })
    .await
}

async fn get_project(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<domain::Project>> {
    db(&st, move |c| {
        see(&actor, &Object::Project(&id))?;
        domain::get_project(c, &id)?
            .map(Json)
            .ok_or(ApiError::NotFound(format!("project {id}")))
    })
    .await
}

/// A project folder is mounted writable into its runs: it must be a real directory outside
/// HyperHQ's data (and not one of its parents), never `/`.
fn check_folder(company_dir: &std::path::Path, folder: Option<&str>) -> ApiResult<()> {
    let Some(f) = folder.filter(|f| !f.is_empty()) else {
        return Ok(());
    };
    let real = std::path::Path::new(f)
        .canonicalize()
        .map_err(|_| bad(format!("folder {f:?} does not exist on the server")))?;
    let data = company_dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|d| d.canonicalize().ok());
    let unsafe_path = real.parent().is_none()
        || data
            .as_ref()
            .is_some_and(|d| real.starts_with(d) || d.starts_with(&real));
    if !std::path::Path::new(f).is_absolute() || !real.is_dir() || unsafe_path {
        return Err(bad("the folder must be a directory outside HyperHQ's data"));
    }
    Ok(())
}

async fn create_project(
    State(st): S,
    actor: Actor,
    Json(mut f): Json<ProjectFields>,
) -> ApiResult<(StatusCode, Json<domain::Project>)> {
    let company_dir = st.sched.layout().company_dir;
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if f.department_id.is_none() {
            f.department_id = Some(departments::default_for(c, None, actor.who())?);
        }
        check_folder(&company_dir, f.folder.as_deref())?;
        let tx = c.transaction()?;
        let p = domain::insert_project(&tx, &f).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(&tx, actor.who(), "project.create", &p.id, &json!({"name": p.name}))?;
        tx.commit()?;
        Ok((StatusCode::CREATED, Json(p)))
    })
    .await
}

async fn update_project(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(f): Json<ProjectFields>,
) -> ApiResult<Json<domain::Project>> {
    let company_dir = st.sched.layout().company_dir;
    db(&st, move |c| {
        check(c, &actor, Permission::ManageProject, Some(&id))?;
        // Where runs read and write (repository, folder) and which connectors (with their
        // secrets) they get is the company's call, not a project's.
        if f.repo_url.is_some()
            || f.repo_secret.is_some()
            || f.folder.is_some()
            || f.connectors.is_some()
            || f.department_id.is_some()
        {
            check(c, &actor, Permission::ManageCompany, None)?;
        }
        check_folder(&company_dir, f.folder.as_deref())?;
        let tx = c.transaction()?;
        let p = domain::update_project(&tx, &id, &f)
            .map_err(|e| bad(format!("{e:#}")))?
            .ok_or_else(|| ApiError::NotFound(format!("project {id}")))?;
        audit::record(
            &tx,
            actor.who(),
            "project.update",
            &id,
            &json!({"name": f.name, "description": f.description, "repo_url": f.repo_url, "repo_secret": f.repo_secret, "folder": f.folder, "connectors": f.connectors, "department": f.department_id}),
        )?;
        tx.commit()?;
        Ok(Json(p))
    })
    .await
}

/// Why new work is refused for an archived project.
const ARCHIVED: &str = "the project is archived";

async fn archive_project(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    set_project_archived(st, actor, id, true).await
}

async fn unarchive_project(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    set_project_archived(st, actor, id, false).await
}

async fn set_project_archived(st: Arc<WorkerState>, actor: Actor, id: String, archived: bool) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let p = domain::get_project(c, &id)?.ok_or_else(|| ApiError::NotFound(format!("project {id}")))?;
        let tx = c.transaction()?;
        domain::set_archived(&tx, &id, archived)?;
        let action = if archived {
            "project.archive"
        } else {
            "project.unarchive"
        };
        audit::record(&tx, actor.who(), action, &id, &json!({"name": p.name}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveQuery {
    contents: Contents,
}

async fn delete_project(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Query(q): Query<RemoveQuery>,
) -> ApiResult<StatusCode> {
    let layout = st.sched.layout();
    let pid = id.clone();
    // Nothing writes into what goes meanwhile: no mirror pass (cards, pages, mappings), no run
    // start and no task folder cleanup (results copied into the project's folder).
    let a = actor.clone();
    db(&st, move |c| check(c, &a, Permission::ManageCompany, None)).await?;
    let passes = nextcloud::hold_passes().await;
    let starts = st.sched.hold_starts().await;
    let left = db(&st, move |c| {
        project_removal::remove(c, &pid, q.contents, actor.who()).map_err(|e| match e {
            Refused::NotFound => ApiError::NotFound(format!("project {pid}")),
            Refused::Busy(why) => ApiError::Conflict(why),
            Refused::Other(e) => e.into(),
        })
    })
    .await?;
    project_removal::clean_files(&layout, &id, q.contents, &left).await;
    drop((starts, passes));
    for w in &left.wakes {
        st.sched.enqueue(&w.agent_id, &w.task_id, w.trigger).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RightBody {
    right: ProjectRight,
}

#[derive(serde::Serialize)]
struct RightRow {
    user_id: String,
    right: String,
}

async fn list_project_rights(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<Vec<RightRow>>> {
    db(&st, move |c| {
        see(&actor, &Object::Project(&id))?;
        let rows = c
            .prepare("SELECT user_id, right FROM project_rights WHERE project_id=?1 ORDER BY user_id")?
            .query_map([&id], |r| {
                Ok(RightRow {
                    user_id: r.get(0)?,
                    right: r.get(1)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(Json(rows))
    })
    .await
}

async fn set_project_right(
    State(st): S,
    actor: Actor,
    Path((id, user_id)): Path<(String, String)>,
    Json(b): Json<RightBody>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageProject, Some(&id))?;
        if domain::get_project(c, &id)?.is_none() {
            return Err(ApiError::NotFound(format!("project {id}")));
        }
        let right = serde_json::to_value(b.right).map_err(anyhow::Error::from)?;
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO project_rights(user_id, project_id, right) VALUES(?1, ?2, ?3)
             ON CONFLICT(user_id, project_id) DO UPDATE SET right=?3",
            params![user_id, id, right.as_str()],
        )?;
        audit::record(
            &tx,
            actor.who(),
            "project_right.set",
            &id,
            &json!({"user_id": user_id, "right": right}),
        )?;
        flag_stranded_tasks(&tx, &user_id)?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn remove_project_right(
    State(st): S,
    actor: Actor,
    Path((id, user_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageProject, Some(&id))?;
        let tx = c.transaction()?;
        tx.execute(
            "DELETE FROM project_rights WHERE user_id=?1 AND project_id=?2",
            params![user_id, id],
        )?;
        audit::record(
            &tx,
            actor.who(),
            "project_right.remove",
            &id,
            &json!({"user_id": user_id}),
        )?;
        flag_stranded_tasks(&tx, &user_id)?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn get_mission(State(st): S, actor: Actor) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        Ok(Json(json!({ "text": domain::mission(c)? })))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MissionBody {
    text: String,
}

async fn set_mission(State(st): S, actor: Actor, Json(b): Json<MissionBody>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        domain::set_mission(&tx, &b.text)?;
        audit::record(&tx, actor.who(), "mission.set", "mission", &json!({"text": b.text}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn list_goals(State(st): S, actor: Actor) -> ApiResult<Json<Vec<domain::Goal>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        Ok(Json(domain::list_goals(c)?))
    })
    .await
}

async fn create_goal(
    State(st): S,
    actor: Actor,
    Json(f): Json<GoalFields>,
) -> ApiResult<(StatusCode, Json<domain::Goal>)> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        let g = domain::insert_goal(&tx, &f).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(
            &tx,
            actor.who(),
            "goal.create",
            &g.id,
            &json!({"title": g.title, "parent": g.parent_goal_id}),
        )?;
        tx.commit()?;
        Ok((StatusCode::CREATED, Json(g)))
    })
    .await
}

async fn update_goal(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(f): Json<GoalFields>,
) -> ApiResult<Json<domain::Goal>> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        let g = domain::update_goal(&tx, &id, &f)
            .map_err(|e| bad(format!("{e:#}")))?
            .ok_or_else(|| ApiError::NotFound(format!("goal {id}")))?;
        audit::record(
            &tx,
            actor.who(),
            "goal.update",
            &id,
            &json!({"title": f.title, "status": f.status, "parent": f.parent_goal_id}),
        )?;
        tx.commit()?;
        Ok(Json(g))
    })
    .await
}

// ---- agents -----------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewAgent {
    name: String,
    model: String,
    effort: Option<String>,
    prompt: String,
    config: Option<AgentConfig>,
    /// Where the agent starts; without it, in its creator's department.
    department_id: Option<String>,
}

/// A listed agent with whether it waits on someone (the avatar's blocked state).
#[derive(serde::Serialize)]
struct ListedAgent {
    #[serde(flatten)]
    agent: store::Agent,
    /// It is assigned a task in status `blocked`: a question, plan or gate request waits on a
    /// person, or the agent set it so itself.
    blocked: bool,
}

async fn list_agents(State(st): S, actor: Actor) -> ApiResult<Json<Vec<ListedAgent>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let blocked = store::blocked_agents(c)?;
        let all = store::list_agents(c)?
            .into_iter()
            .filter(|a| visible(&actor, &Object::Agent(&a.id)))
            .map(|a| ListedAgent {
                blocked: blocked.contains(&a.id),
                agent: a,
            })
            .collect();
        Ok(Json(all))
    })
    .await
}

fn save_error(e: agents::SaveError) -> ApiError {
    match e {
        agents::SaveError::Invalid(m) => bad(m),
        agents::SaveError::Db(e) => ApiError::Internal(e),
    }
}

/// Creates an agent from plain JSON fields; `POST /agents/import` takes an AGENT.md instead.
async fn create_agent(
    State(st): S,
    actor: Actor,
    Json(a): Json<NewAgent>,
) -> ApiResult<(StatusCode, Json<store::Agent>)> {
    let front = agents::front_from(&a.name, &a.model, a.effort.as_deref(), &a.config.unwrap_or_default());
    let doc = agents::AgentDoc {
        front,
        prompt: a.prompt,
    };
    save_agent(&st, actor, None, doc, None, a.department_id)
        .await
        .map(|a| (StatusCode::CREATED, Json(a)))
}

/// A person's save of an agent. An admin's also moves the agent's own secret grants along with the
/// changes to its `secrets:` list; agents' and templates' saves go straight to `agents::save`.
fn save_and_grant(
    c: &Connection,
    actor: &Actor,
    id: Option<&str>,
    doc: &agents::AgentDoc,
    department: Option<&str>,
) -> ApiResult<store::Agent> {
    let before = match id {
        Some(id) => agents::doc_of(c, id)?.map(|d| d.front.secrets).unwrap_or_default(),
        None => vec![],
    };
    let agent = agents::save_in(c, id, doc, actor.who(), department).map_err(save_error)?;
    if actor.can(Permission::ManageCompany, None) {
        grants::sync_agent_list(c, &agent.id, &before, &doc.front.secrets, actor.who())?;
    }
    Ok(agent)
}

async fn save_agent(
    st: &WorkerState,
    actor: Actor,
    id: Option<String>,
    doc: agents::AgentDoc,
    base_revision: Option<i64>,
    department: Option<String>,
) -> ApiResult<store::Agent> {
    db(st, move |c| {
        check(c, &actor, Permission::ManageAgents, None)?;
        let tx = c.transaction()?;
        // Saved over a newer revision than the editor loaded, the edit would silently undo it.
        if let (Some(base), Some(id)) = (base_revision, id.as_deref()) {
            let current: Option<i64> =
                tx.query_row("SELECT MAX(rev) FROM agent_revisions WHERE agent_id=?1", [id], |r| {
                    r.get(0)
                })?;
            if current.is_some_and(|cur| cur != base) {
                return Err(ApiError::Conflict(
                    "AGENT.md changed since you opened it; reload to see the new revision".into(),
                ));
            }
        }
        if let Some(d) = &department {
            department_or_404(&tx, d)?;
        }
        let agent = save_and_grant(&tx, &actor, id.as_deref(), &doc, department.as_deref())?;
        tx.commit()?;
        Ok(agent)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentMdBody {
    agent_md: String,
    /// The newest revision the editor loaded; a newer one makes the save fail instead of undoing it.
    #[serde(default)]
    base_revision: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportAgent {
    agent_md: String,
    department_id: Option<String>,
}

async fn import_agent(
    State(st): S,
    actor: Actor,
    Json(b): Json<ImportAgent>,
) -> ApiResult<(StatusCode, Json<store::Agent>)> {
    let doc = agents::parse(&b.agent_md).map_err(bad)?;
    save_agent(&st, actor, None, doc, None, b.department_id)
        .await
        .map(|a| (StatusCode::CREATED, Json(a)))
}

async fn get_agent(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<store::Agent>> {
    db(&st, move |c| {
        see(&actor, &Object::Agent(&id))?;
        store::get_agent(c, &id)?
            .map(Json)
            .ok_or(ApiError::NotFound(format!("agent {id}")))
    })
    .await
}

/// The agent as an AGENT.md file (export).
async fn get_agent_md(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Response> {
    let doc = db(&st, move |c| {
        see(&actor, &Object::Agent(&id))?;
        agents::doc_of(c, &id)?.ok_or(ApiError::NotFound(format!("agent {id}")))
    })
    .await?;
    Ok(([("content-type", "text/markdown; charset=utf-8")], agents::render(&doc)).into_response())
}

async fn put_agent_md(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(b): Json<AgentMdBody>,
) -> ApiResult<Json<store::Agent>> {
    let doc = agents::parse(&b.agent_md).map_err(bad)?;
    save_agent(&st, actor, Some(id), doc, b.base_revision, None)
        .await
        .map(Json)
}

/// The agent's AGENT.md as fields, for the form editor.
async fn get_agent_doc(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    let doc = db(&st, move |c| {
        see(&actor, &Object::Agent(&id))?;
        agents::doc_of(c, &id)?.ok_or(ApiError::NotFound(format!("agent {id}")))
    })
    .await?;
    Ok(Json(json!({"front": doc.front, "prompt": doc.prompt})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentDocBody {
    front: agents::Front,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    base_revision: Option<i64>,
}

/// Saves the form editor's fields; the same checks and revision history as an AGENT.md upload.
async fn put_agent_doc(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(b): Json<AgentDocBody>,
) -> ApiResult<Json<store::Agent>> {
    let doc = agents::AgentDoc {
        front: b.front,
        prompt: b.prompt.trim().to_owned(),
    };
    save_agent(&st, actor, Some(id), doc, b.base_revision, None)
        .await
        .map(Json)
}

async fn agent_revisions(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<Vec<agents::Revision>>> {
    db(&st, move |c| {
        see(&actor, &Object::Agent(&id))?;
        Ok(Json(agents::revisions(c, &id)?))
    })
    .await
}

/// Restoring writes the old document as a new revision; history is never rewritten.
async fn restore_revision(
    State(st): S,
    actor: Actor,
    Path((id, rev)): Path<(String, i64)>,
) -> ApiResult<Json<store::Agent>> {
    let i = id.clone();
    let body = db(&st, move |c| {
        agents::revision_body(c, &i, rev)?.ok_or(ApiError::NotFound(format!("revision {rev}")))
    })
    .await?;
    let doc = agents::parse(&body).map_err(bad)?;
    save_agent(&st, actor, Some(id), doc, None, None).await.map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentPatch {
    paused: Option<bool>,
    /// Moves the agent to another department (org model spec §4).
    department_id: Option<String>,
}

async fn patch_agent(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(p): Json<AgentPatch>,
) -> ApiResult<Json<store::Agent>> {
    let agent = db(&st, move |c| {
        let agent = store::get_agent(c, &id)?.ok_or(ApiError::NotFound(format!("agent {id}")))?;
        // A personal agent's person picks which of their departments it belongs to.
        let own_move = p.paused.is_none()
            && agent.owner_user_id.as_deref() == Some(actor.id.as_str())
            && match &p.department_id {
                Some(d) => departments::of_user(c, &actor.id)?.contains(d),
                None => false,
            };
        if !own_move {
            check(c, &actor, Permission::ManageAgents, None)?;
        }
        let tx = c.transaction()?;
        if let Some(d) = &p.department_id {
            department_or_404(&tx, d)?;
            if let Some(boss) = &agent.reports_to {
                departments::check_reports_to(&tx, d, Some(&id), boss).map_err(bad)?;
            }
            tx.execute("UPDATE agents SET department_id=?2 WHERE id=?1", params![id, d])?;
            audit::record(&tx, actor.who(), "agent.move", &id, &json!({"department": d}))?;
        }
        if let Some(paused) = p.paused {
            let n = tx.execute("UPDATE agents SET paused=?2 WHERE id=?1", params![id, paused])?;
            if n == 0 {
                return Err(ApiError::NotFound(format!("agent {id}")));
            }
            audit::record(
                &tx,
                actor.who(),
                if paused { "agent.pause" } else { "agent.resume" },
                &id,
                &json!({}),
            )?;
        }
        tx.commit()?;
        store::get_agent(c, &id)?.ok_or(ApiError::NotFound(format!("agent {id}")))
    })
    .await?;
    st.sched.poke();
    Ok(Json(agent))
}

// ---- tasks ------------------------------------------------------------------------------------

/// Whether a member may be a task's assignee: they need write access to tasks in its project.
pub(crate) fn may_take_tasks(c: &Connection, user_id: &str, project: Option<&str>) -> ApiResult<bool> {
    let person = Actor {
        kind: ActorKind::Human,
        id: user_id.to_owned(),
        name: String::new(),
        role: authz::member_role(c, user_id)?,
        scopes: Vec::new(),
    };
    Ok(check(c, &person, Permission::WriteTasks, project).is_ok())
}

fn validate_refs(c: &Connection, n: &NewTask) -> ApiResult<()> {
    if let Some(a) = n.assignee_agent_id.as_deref().filter(|a| !a.is_empty())
        && store::get_agent(c, a)?.is_none()
    {
        return Err(bad("unknown assignee"));
    }
    if let Some(u) = n.assignee_user_id.as_deref().filter(|u| !u.is_empty()) {
        if n.assignee_agent_id.as_deref().is_some_and(|a| !a.is_empty()) {
            return Err(bad("a task has one assignee: an agent or a person"));
        }
        if authz::member_role(c, u)?.is_none() {
            return Err(bad("the person is not a member of this company"));
        }
        if !may_take_tasks(c, u, n.project_id.as_deref())? {
            return Err(bad("the person may not work on tasks in this project"));
        }
    }
    if let Some(p) = &n.project_id
        && domain::get_project(c, p)?.is_none()
    {
        return Err(bad("unknown project"));
    }
    if let Some(g) = &n.goal_id
        && domain::get_goal(c, g)?.is_none()
    {
        return Err(bad("unknown goal"));
    }
    if let Some(t) = &n.parent_task_id
        && store::get_task(c, t)?.is_none()
    {
        return Err(bad("unknown parent task"));
    }
    if let Some(p) = &n.priority
        && !PRIORITIES.contains(&p.as_str())
    {
        return Err(bad(format!("priority must be one of {}", PRIORITIES.join(", "))));
    }
    Ok(())
}

#[derive(Deserialize)]
struct TaskQuery {
    project_id: Option<String>,
}

/// A listed task with the unfinished tasks the reader sees that wait on it (the dashboard's
/// "blocks N more"), its newest activity (edit, status change or comment) and whether the reader,
/// a person, has not seen that yet.
#[derive(serde::Serialize)]
struct ListedTask {
    #[serde(flatten)]
    task: store::Task,
    blocks: Vec<String>,
    activity_ms: i64,
    unread: bool,
}

async fn list_tasks(State(st): S, actor: Actor, Query(q): Query<TaskQuery>) -> ApiResult<Json<Vec<ListedTask>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut blocks: std::collections::HashMap<String, Vec<String>> = Default::default();
        for (on, t) in store::open_dependents(c)? {
            if visible(&actor, &Object::task(&t)) {
                blocks.entry(on).or_default().push(t.id);
            }
        }
        let mut all = store::list_tasks(c, q.project_id.as_deref())?;
        all.retain(|t| visible(&actor, &Object::task(t)));
        let person = (actor.kind == ActorKind::Human).then_some(actor.id.as_str());
        let activity = store::task_activity(c, person)?;
        Ok(Json(
            all.into_iter()
                .map(|t| {
                    let (activity_ms, unread) = activity.get(&t.id).copied().unwrap_or((t.updated_ms, false));
                    ListedTask {
                        blocks: blocks.remove(&t.id).unwrap_or_default(),
                        activity_ms,
                        unread,
                        task: t,
                    }
                })
                .collect(),
        ))
    })
    .await
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

/// Company-wide full-text search, hits grouped by kind; each hit asks `visible`.
async fn search(State(st): S, actor: Actor, Query(q): Query<SearchQuery>) -> ApiResult<Json<super::search::Hits>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        Ok(Json(super::search::query(c, &q.q, None, |o| visible(&actor, o))?))
    })
    .await
}

#[derive(Deserialize)]
struct NewTaskQuery {
    /// `later`: queue no run now, `POST /tasks/{id}/start` does (the web uploads files in between).
    start: Option<String>,
}

async fn create_task(
    State(st): S,
    actor: Actor,
    Query(q): Query<NewTaskQuery>,
    Json(n): Json<NewTask>,
) -> ApiResult<(StatusCode, Json<store::Task>)> {
    if q.start.as_deref().is_some_and(|s| s != "later") {
        return Err(bad("start can only be later"));
    }
    let (task, waiting, lead) = insert_task_as(&st, actor, n).await?;
    if q.start.is_none() {
        queue_new_task(&st, &task, waiting, lead).await?;
    }
    Ok((StatusCode::CREATED, Json(task)))
}

/// Queues what creating the task would have queued. Does nothing for a task that has a run or is
/// finished.
async fn start_task(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let found = db(&st, move |c| {
        let task = task_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, task.project_id.as_deref())?;
        if let Some(a) = &task.assignee_agent_id {
            may_use_agent(c, &actor, a)?;
        }
        let ran: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM runs WHERE task_id=?1)", [&id], |r| {
            r.get(0)
        })?;
        if ran || matches!(task.status.as_str(), "done" | "cancelled") {
            return Ok(None);
        }
        // Like `announce_triage`, which told a lead person already.
        let lead = if task.triage && departments::lead_user(c, &task.department_id)?.is_none() {
            department_or_404(c, &task.department_id)?.lead_agent_id
        } else {
            None
        };
        let waiting = domain::has_open_dependencies(c, &id)?;
        audit::record(c, actor.who(), "task.start", &id, &json!({}))?;
        Ok(Some((task, waiting, lead)))
    })
    .await?;
    if let Some((task, waiting, lead)) = found {
        queue_new_task(&st, &task, waiting, lead).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Creates a task as `actor`; shared by the HTTP API and the agents' MCP tools.
pub(crate) async fn create_task_as(st: &WorkerState, actor: Actor, n: NewTask) -> ApiResult<store::Task> {
    let (task, waiting, lead) = insert_task_as(st, actor, n).await?;
    queue_new_task(st, &task, waiting, lead).await?;
    Ok(task)
}

/// The runs a new task asks for: its assignee's, or the lead's of the inbox it waits in.
async fn queue_new_task(st: &WorkerState, task: &store::Task, waiting: bool, lead: Option<String>) -> ApiResult<()> {
    // A task with open dependencies starts when they are done, not on assignment.
    if let Some(a) = task.assignee_agent_id.as_deref().filter(|_| !waiting) {
        st.sched.enqueue(a, &task.id, "assignment").await?;
    }
    if let Some(a) = lead {
        st.sched.enqueue(&a, &task.id, "triage").await?;
    }
    Ok(())
}

/// The task, whether it waits for dependencies, and the agent lead of the inbox it went to.
async fn insert_task_as(
    st: &WorkerState,
    actor: Actor,
    mut n: NewTask,
) -> ApiResult<(store::Task, bool, Option<String>)> {
    if n.title.trim().is_empty() {
        return Err(bad("title is required"));
    }
    // An empty assignee is no assignee.
    n.assignee_agent_id = n.assignee_agent_id.filter(|a| !a.is_empty());
    n.assignee_user_id = n.assignee_user_id.filter(|u| !u.is_empty());
    let (task, waiting, lead) = db(st, move |c| {
        let named = n.department_id.is_some();
        // A sub-task belongs to its parent's project and goal unless named otherwise, and creating
        // one needs write access in the parent's project.
        if let Some(pid) = n.parent_task_id.clone() {
            let parent = store::get_task(c, &pid)?.ok_or_else(|| bad("unknown parent task"))?;
            check(c, &actor, Permission::WriteTasks, parent.project_id.as_deref())?;
            n.project_id = n.project_id.or(parent.project_id);
            n.goal_id = n.goal_id.or(parent.goal_id);
            // Without a project it stays in the parent's department, not the creator's.
            if n.project_id.is_none() {
                n.department_id = n.department_id.or(Some(parent.department_id));
            }
        }
        // Naming a department sends the task there: without an assignee, and from someone outside
        // it, it waits in that department's inbox (org model spec §4). An inherited one does not.
        let mut triage = false;
        match &n.department_id {
            Some(d) => {
                departments::get(c, d)?.ok_or_else(|| bad("unknown department"))?;
                // A project of another department does not follow the task.
                if let Some(p) = n.project_id.as_deref().and_then(|p| domain::get_project(c, p).transpose())
                    && p?.department_id != *d
                {
                    n.project_id = None;
                }
                triage = named
                    && n.assignee_agent_id.is_none()
                    && n.assignee_user_id.is_none()
                    && !belongs(c, &actor, d)?;
            }
            None => {
                n.department_id = Some(departments::default_for_task(
                    c,
                    n.project_id.as_deref(),
                    n.assignee_agent_id.as_deref(),
                    actor.who(),
                )?)
            }
        }
        check(c, &actor, Permission::WriteTasks, n.project_id.as_deref())?;
        validate_refs(c, &n)?;
        if let Some(a) = &n.assignee_agent_id {
            may_use_agent(c, &actor, a)?;
        }
        for d in &n.depends_on {
            task_or_404(c, d).map_err(|_| bad(format!("unknown dependency {d}")))?;
        }
        // Sub-tasks of the project's own tasks stay possible, so running work can finish.
        if let Some(p) = &n.project_id
            && domain::is_archived(c, p)?
        {
            let parent = n.parent_task_id.as_deref().and_then(|t| store::get_task(c, t).transpose()).transpose()?;
            if parent.is_none_or(|t| t.project_id.as_deref() != Some(p)) {
                return Err(bad(ARCHIVED));
            }
        }
        let tx = c.transaction()?;
        let mut t = store::insert_task(&tx, &n)?;
        tx.execute(
            "UPDATE tasks SET created_by_kind=?2, created_by_id=?3, triage=?4 WHERE id=?1",
            params![t.id, actor.kind.as_str(), actor.id, triage],
        )?;
        t.triage = triage;
        let lead = if triage { announce_triage(&tx, &t)? } else { None };
        for d in &n.depends_on {
            domain::add_dependency(&tx, &t.id, d).map_err(|e| bad(format!("{e:#}")))?;
        }
        audit::record(
            &tx,
            actor.who(),
            "task.create",
            &t.id,
            &json!({"title": t.title, "assignee": t.assignee_agent_id, "project": t.project_id, "depends_on": n.depends_on}),
        )?;
        if let Some(p) = t.assignee_user_id.as_deref().filter(|p| *p != actor.id) {
            // Review before delivery (spec §4): an agent's task for a person waits for a person.
            if actor.kind == ActorKind::Agent && domain::is_on(&tx, "review_before_delivery", t.project_id.as_deref())? {
                tx.execute("UPDATE tasks SET held=1 WHERE id=?1", [&t.id])?;
                let msg = format!("An agent wants to give a task to a person: {}", t.title);
                let approvers = domain::delivery_approvers(&tx, &t.id)?;
                // Nobody to ask by name (no lead, no admin member): everyone who may act sees it.
                // The task itself is what gets decided (`/tasks/{id}/release`).
                if approvers.is_empty() {
                    store::upsert_inbox_ref(&tx, "delivery_review", Some(&t.id), None, Some(&t.id), &msg)?;
                }
                for approver in approvers {
                    store::notify_user_ref(&tx, &approver, "delivery_review", Some(&t.id), Some(&t.id), &msg)?;
                }
            } else {
                store::notify_user(&tx, p, "task_assigned", Some(&t.id), &format!("New task for you: {}", t.title))?;
            }
        }
        let waiting = domain::has_open_dependencies(&tx, &t.id)?;
        if actor.kind == ActorKind::Human {
            store::mark_read(&tx, &actor.id, &t.id)?;
        }
        tx.commit()?;
        Ok((t, waiting, lead))
    })
    .await?;
    Ok((task, waiting, lead))
}

/// Whether the actor works in `department`: a person as a member or its lead, an agent as its own.
fn belongs(c: &Connection, actor: &Actor, department: &str) -> ApiResult<bool> {
    Ok(match actor.kind {
        ActorKind::Human => {
            departments::of_user(c, &actor.id)?.iter().any(|d| d == department)
                || departments::leads(c, &actor.id, department)?
        }
        ActorKind::Agent => store::get_agent(c, &actor.id)?.is_some_and(|a| a.department_id == department),
        _ => false,
    })
}

/// A new card in a department's inbox. A person leading it gets a card of their own; an agent
/// leading it is returned, to be woken on the task; without a lead the card is shared.
fn announce_triage(c: &Connection, task: &store::Task) -> ApiResult<Option<String>> {
    let d = department_or_404(c, &task.department_id)?;
    let msg = format!("New in the {} inbox: {}", d.name, task.title);
    match (departments::lead_user(c, &d.id)?, d.lead_agent_id) {
        (Some(u), _) => store::notify_user(c, &u, "handover", Some(&task.id), &msg)?,
        (None, Some(a)) => return Ok(Some(a)),
        (None, None) => store::upsert_inbox(c, "handover", Some(&task.id), None, &msg)?,
    }
    Ok(None)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Handover {
    department_id: String,
}

async fn handover_task(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(h): Json<Handover>,
) -> ApiResult<Json<store::Task>> {
    handover_as(&st, actor, id, h.department_id).await.map(Json)
}

/// Sends a task to another department's inbox (org model spec §4): no assignee any more, and no
/// project unless it belongs to the target department.
pub(crate) async fn handover_as(
    st: &WorkerState,
    actor: Actor,
    id: String,
    department: String,
) -> ApiResult<store::Task> {
    let (a, i, d) = (actor.clone(), id.clone(), department.clone());
    let foreign_project = db(st, move |c| {
        let t = task_or_404(c, &i)?;
        check(c, &a, Permission::WriteTasks, t.project_id.as_deref())?;
        departments::get(c, &d)?.ok_or_else(|| bad("unknown department"))?;
        if t.department_id == d {
            return Err(bad("the task is already in that department"));
        }
        if matches!(t.status.as_str(), "done" | "cancelled") {
            return Err(bad("a finished task cannot be handed over"));
        }
        let project = t
            .project_id
            .as_deref()
            .and_then(|p| domain::get_project(c, p).transpose());
        let foreign = match project {
            Some(p) => p?.department_id != d,
            None => false,
        };
        Ok(foreign)
    })
    .await?;
    // One update: the assignee is cleared the usual way (whoever works on the task stops), and
    // the move happens in the same transaction.
    let u = TaskUpdate {
        assignee_agent_id: Some(String::new()),
        project_id: foreign_project.then(String::new),
        handover: Some(department),
        ..Default::default()
    };
    update_task_as(st, actor, id, u).await
}

async fn get_task(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| {
        let task = seen_task(c, &actor, &id)?;
        // A person who opens a task has read it.
        if actor.kind == ActorKind::Human {
            store::mark_read(c, &actor.id, &id)?;
        }
        let comments = store::recent_comments(c, &id, 1000)?;
        let deps = domain::dependencies(c, &id)?;
        let children = domain::children(c, &id)?;
        let documents = seen_documents(&actor, documents::attached(c, &id)?);
        // Whether the reader may change it or add sub-tasks; the UI hides those controls otherwise.
        let may_write = check(c, &actor, Permission::WriteTasks, task.project_id.as_deref()).is_ok();
        // Comments a running run took while it worked (steer): the thread marks them.
        let steered: Vec<String> = c
            .prepare(
                "SELECT sc.comment_id FROM steered_comments sc JOIN comments cm ON cm.id=sc.comment_id
                 WHERE cm.task_id=?1",
            )?
            .query_map([&id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(Json(
            json!({ "task": task, "comments": comments, "depends_on": deps, "children": children,
            "documents": documents, "may_write": may_write, "steered": steered }),
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadMarks {
    ids: Vec<String>,
    read: bool,
}

/// A person marks tasks read or unread (the board's list); opening a task marks it read by itself.
async fn mark_tasks_read(State(st): S, actor: Actor, Json(m): Json<ReadMarks>) -> ApiResult<StatusCode> {
    if actor.kind != ActorKind::Human {
        return Err(ApiError::Forbidden);
    }
    if m.ids.len() > 1000 {
        return Err(bad("at most 1000 tasks at once"));
    }
    db(&st, move |c| {
        let tx = c.transaction()?;
        for id in &m.ids {
            seen_task(&tx, &actor, id)?;
            if m.read {
                store::mark_read(&tx, &actor.id, id)?;
            } else {
                store::mark_unread(&tx, &actor.id, id)?;
            }
        }
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    approve: bool,
}

/// A team lead or admin lets an agent's task through to a person, or rejects it (spec §4).
async fn release_task(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(r): Json<Release>,
) -> ApiResult<StatusCode> {
    let wakes = db(&st, move |c| {
        // Leads decide for their reports, but must still be members who can see the task.
        let task = seen_task(c, &actor, &id)?;
        if !task.held {
            return Err(bad("this task was already decided or never waited for approval"));
        }
        let person = task.assignee_user_id.clone();
        if !domain::delivery_approvers(c, &id)?.contains(&actor.id) {
            check(c, &actor, Permission::ManageProject, task.project_id.as_deref())?;
        }
        let mut wakes = Vec::new();
        let tx = c.transaction()?;
        tx.execute(
            "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='delivery_review' AND resolved_ms IS NULL",
            params![id, now_ms()],
        )?;
        if r.approve {
            tx.execute(
                "UPDATE tasks SET held=0, updated_ms=?2 WHERE id=?1",
                params![id, now_ms()],
            )?;
            if let Some(p) = &person {
                store::notify_user(
                    &tx,
                    p,
                    "task_assigned",
                    Some(&id),
                    &format!("New task for you: {}", task.title),
                )?;
            }
        } else {
            // Cancelled like any other task: whoever waits on it hears of it.
            store::set_task_status(&tx, actor.who(), &id, "cancelled")?;
            tx.execute("UPDATE tasks SET held=0 WHERE id=?1", [&id])?;
            wakes = domain::wakes_after_status(&tx, &id, "cancelled")?;
            domain::block_dependents_of_cancelled(&tx, actor.who(), &id)?;
            store::insert_comment(
                &tx,
                &id,
                "system",
                Some(&actor.id),
                "Not passed on to the person (review before delivery).",
            )?;
        }
        audit::record(&tx, actor.who(), "task.release", &id, &json!({"approve": r.approve}))?;
        tx.commit()?;
        Ok(wakes)
    })
    .await?;
    for w in wakes {
        st.sched.enqueue(&w.agent_id, &w.task_id, w.trigger).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn get_settings(State(st): S, actor: Actor) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut company = serde_json::Map::new();
        for (k, _, _) in domain::SETTINGS {
            company.insert((*k).to_owned(), json!(domain::setting(c, k, None)?));
        }
        let mut q = c.prepare("SELECT key, project_id, value FROM settings WHERE project_id != '' ORDER BY project_id, key")?;
        let overrides: Vec<serde_json::Value> = q
            .query_map([], |r| Ok(json!({"key": r.get::<_, String>(0)?, "project_id": r.get::<_, String>(1)?, "value": r.get::<_, String>(2)?})))?
            .collect::<Result<_, _>>()?;
        Ok(Json(json!({"company": company, "projects": overrides})))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingBody {
    value: String,
    project_id: Option<String>,
}

/// Ends a project's override: the project follows the company value again.
async fn delete_project_setting(
    State(st): S,
    actor: Actor,
    Path((id, key)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        domain::get_project(c, &id)?.ok_or_else(|| ApiError::NotFound(format!("project {id}")))?;
        check(c, &actor, Permission::ManageProject, Some(&id))?;
        c.execute("DELETE FROM settings WHERE key=?1 AND project_id=?2", params![key, id])?;
        audit::record(c, actor.who(), "setting.inherit", &key, &json!({"project": id}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn put_setting(
    State(st): S,
    actor: Actor,
    Path(key): Path<String>,
    Json(b): Json<SettingBody>,
) -> ApiResult<StatusCode> {
    domain::check_setting(&key, &b.value).map_err(|e| bad(format!("{e:#}")))?;
    db(&st, move |c| {
        match &b.project_id {
            Some(p) => {
                domain::get_project(c, p)?.ok_or_else(|| ApiError::NotFound(format!("project {p}")))?;
                check(c, &actor, Permission::ManageProject, Some(p))?
            }
            None => check(c, &actor, Permission::ManageCompany, None)?,
        }
        if let Some(name) = b.value.strip_prefix("agent:").map(|n| n.strip_suffix("+human").unwrap_or(n)) {
            let personal: bool = c
                .query_row("SELECT owner_user_id IS NOT NULL FROM agents WHERE name=?1", [name], |r| r.get(0))
                .optional()?
                .unwrap_or(false);
            if personal {
                return Err(bad("a personal agent cannot be the company's reviewer"));
            }
        }
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO settings(key, project_id, value) VALUES(?1, ?2, ?3) ON CONFLICT(key, project_id) DO UPDATE SET value=?3",
            params![key, b.project_id.as_deref().unwrap_or(""), b.value],
        )?;
        audit::record(&tx, actor.who(), "setting.set", &key, &json!({"value": b.value, "project": b.project_id}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DependencyBody {
    depends_on: String,
}

async fn add_dependency(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(b): Json<DependencyBody>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        let task = task_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, task.project_id.as_deref())?;
        task_or_404(c, &b.depends_on)?;
        let tx = c.transaction()?;
        domain::add_dependency(&tx, &id, &b.depends_on).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(
            &tx,
            actor.who(),
            "task.dependency.add",
            &id,
            &json!({"depends_on": b.depends_on}),
        )?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn remove_dependency(
    State(st): S,
    actor: Actor,
    Path((id, dep)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let (task, waiting) = db(&st, move |c| {
        let task = task_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, task.project_id.as_deref())?;
        let tx = c.transaction()?;
        if !domain::remove_dependency(&tx, &id, &dep)? {
            return Err(ApiError::NotFound(format!("dependency {dep}")));
        }
        audit::record(
            &tx,
            actor.who(),
            "task.dependency.remove",
            &id,
            &json!({"depends_on": dep}),
        )?;
        let waiting = domain::has_open_dependencies(&tx, &id)?;
        tx.commit()?;
        Ok((task, waiting))
    })
    .await?;
    // Removing the last open dependency lets the task start.
    if let Some(a) = task
        .assignee_agent_id
        .as_deref()
        .filter(|_| !waiting && task.status == "open")
    {
        st.sched.enqueue(a, &task.id, "dependency_done").await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    pub assignee_agent_id: Option<String>,
    pub assignee_user_id: Option<String>,
    pub project_id: Option<String>,
    pub goal_id: Option<String>,
    pub labels: Option<Vec<String>>,
    pub priority: Option<String>,
    pub due_ms: Option<i64>,
    /// Set by `handover_as` only: the department whose inbox the task moves to.
    #[serde(skip)]
    pub handover: Option<String>,
    /// Set by the `take_over` tool only: fails unless the task is still `done`, so one agent wins.
    #[serde(skip)]
    pub take_over: bool,
}

pub(crate) const STATUSES: &[&str] = &["open", "in_progress", "in_review", "done", "blocked", "cancelled"];

/// Changing the assignee, or moving a task back to `open`, wakes the assignee. Reassigning or
/// closing a task stops whoever is still working on it.
async fn update_task(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(u): Json<TaskUpdate>,
) -> ApiResult<Json<store::Task>> {
    update_task_as(&st, actor, id, u).await.map(Json)
}

/// The review gate (spec §12): an agent's `done` becomes `in_review` until the configured reviewer
/// (a person, or the named agent woken with trigger `review`) moves it on. The reviewer agent
/// itself passes, unless the gate is `agent:<name>+human`: then its approval goes on to a person.
/// Returns the status to set and the reviewer to wake.
fn review_gate(
    c: &Connection,
    actor: &Actor,
    before: &store::Task,
    status: Option<String>,
) -> ApiResult<(Option<String>, Option<domain::Wake>)> {
    if status.as_deref() != Some("done") || actor.kind != ActorKind::Agent || before.status == "done" {
        return Ok((status, None));
    }
    let gate = domain::setting(c, "review_gate", before.project_id.as_deref())?;
    if gate == "none" {
        return Ok((status, None));
    }
    let (agent_gate, then_human) = match gate.strip_suffix("+human") {
        Some(g) => (g, true),
        None => (gate.as_str(), false),
    };
    let reviewer: Option<String> = match agent_gate.strip_prefix("agent:") {
        Some(name) => c
            // Never a personal agent: a member could otherwise claim a free reviewer name.
            .query_row(
                "SELECT id FROM agents WHERE name=?1 AND owner_user_id IS NULL",
                [name],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    let in_review = Some("in_review".to_owned());
    match reviewer {
        Some(r) if r == actor.id && !then_human => Ok((status, None)),
        Some(r) if r != actor.id => Ok((
            in_review,
            Some(domain::Wake {
                agent_id: r,
                task_id: before.id.clone(),
                trigger: "review",
            }),
        )),
        // A person reviews: whoever created the task, else anyone who may act on it. A named
        // reviewer agent that does not exist (any more) also falls back to people.
        _ => {
            let what = if reviewer.as_deref() == Some(actor.id.as_str()) {
                "approved"
            } else {
                "finished"
            };
            let msg = format!(
                "{} {what} {:?}; review it and set it to done or back to open.",
                actor.name, before.title
            );
            store::notify_review(c, &before.id, None, &msg)?;
            Ok((in_review, None))
        }
    }
}

pub(crate) async fn update_task_as(
    st: &WorkerState,
    actor: Actor,
    id: String,
    u: TaskUpdate,
) -> ApiResult<store::Task> {
    if let Some(s) = &u.status
        && !STATUSES.contains(&s.as_str())
    {
        return Err(bad(format!("status must be one of {}", STATUSES.join(", "))));
    }
    // An agent that closes or reassigns a task from its run keeps that run: it still writes its final answer.
    let closer = (actor.kind == ActorKind::Agent).then(|| actor.id.clone());
    let (before, after, wakes, waiting) = db(st, move |c| {
        let before = task_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, before.project_id.as_deref())?;
        // A person's own change is no news to them; news they have not seen stays unread.
        let read_before = actor.kind == ActorKind::Human && !store::is_unread(c, &actor.id, &id)?;
        if u.take_over && before.status != "done" {
            return Err(ApiError::Conflict("Someone else already reopened this task.".into()));
        }
        if let Some(p) = u.project_id.as_deref().filter(|p| !p.is_empty()) {
            // Moving a task into a project needs write access there too.
            check(c, &actor, Permission::WriteTasks, Some(p))?;
        }
        if let Some(p) = u.project_id.as_deref().filter(|p| !p.is_empty())
            && before.project_id.as_deref() != Some(p)
            && domain::is_archived(c, p)?
        {
            return Err(bad(ARCHIVED));
        }
        // A person assignee is checked against the project the task ends up in, also when it moves.
        let project = match u.project_id.as_deref() {
            Some(p) => Some(p.to_owned()).filter(|p| !p.is_empty()),
            None => before.project_id.clone(),
        };
        // An empty person changes nothing (only a new agent clears the person), so it is no assignee.
        let person = match (u.assignee_user_id.as_deref().filter(|p| !p.is_empty()), &u.assignee_agent_id) {
            (Some(p), _) => Some(p.to_owned()),
            (None, None) if u.project_id.is_some() => before.assignee_user_id.clone(),
            _ => None,
        };
        // A task changes its department by handover only (org model spec §4), so it cannot take
        // a project of another department.
        if u.handover.is_none()
            && let Some(p) = u.project_id.as_deref().filter(|p| !p.is_empty())
            && domain::get_project(c, p)?.is_some_and(|p| p.department_id != before.department_id)
        {
            return Err(bad("that project belongs to another department: hand the task over first"));
        }
        let refs = NewTask {
            assignee_agent_id: u.assignee_agent_id.clone(),
            assignee_user_id: person,
            project_id: project,
            goal_id: u.goal_id.clone().filter(|g| !g.is_empty()),
            priority: u.priority.clone(),
            ..Default::default()
        };
        validate_refs(c, &refs)?;
        if let Some(a) = refs.assignee_agent_id.as_deref().filter(|a| !a.is_empty()) {
            may_use_agent(c, &actor, a)?;
        }
        let tx = c.transaction()?;
        let now = now_ms();
        if let Some(t) = &u.title {
            if t.trim().is_empty() {
                return Err(bad("title must not be empty"));
            }
            tx.execute("UPDATE tasks SET title=?2, updated_ms=?3 WHERE id=?1", params![id, t, now])?;
        }
        if let Some(d) = &u.description {
            tx.execute("UPDATE tasks SET description=?2, updated_ms=?3 WHERE id=?1", params![id, d, now])?;
        }
        // One assignee: setting an agent clears the person and the other way round; an empty
        // agent leaves the task unassigned.
        if let Some(a) = &u.assignee_agent_id {
            tx.execute(
                "UPDATE tasks SET assignee_agent_id=NULLIF(?2, ''), assignee_user_id=NULL, updated_ms=?3 WHERE id=?1",
                params![id, a, now],
            )?;
        }
        let reassigned = u.assignee_agent_id.is_some() || u.assignee_user_id.as_deref().is_some_and(|p| !p.is_empty());
        // Someone took it on: it leaves the department's inbox.
        if before.triage && (refs.assignee_agent_id.as_deref().is_some_and(|a| !a.is_empty()) || refs.assignee_user_id.is_some()) {
            tx.execute("UPDATE tasks SET triage=0 WHERE id=?1", [&id])?;
            tx.execute(
                "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='handover' AND resolved_ms IS NULL",
                params![id, now],
            )?;
        }
        if reassigned {
            // The previous person's notices go; a person choosing the assignee also decides a held task.
            tx.execute(
                "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND resolved_ms IS NULL
                   AND kind IN ('task_assigned', 'reminder', 'assignee_without_rights')",
                params![id, now],
            )?;
            if actor.kind == ActorKind::Human && before.held {
                tx.execute("UPDATE tasks SET held=0 WHERE id=?1", [&id])?;
                tx.execute(
                    "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='delivery_review' AND resolved_ms IS NULL",
                    params![id, now],
                )?;
            }
        }
        if let Some(p) = u.assignee_user_id.as_deref().filter(|p| !p.is_empty()) {
            tx.execute(
                "UPDATE tasks SET assignee_user_id=?2, assignee_agent_id=NULL, updated_ms=?3 WHERE id=?1",
                params![id, p, now],
            )?;
            if p != actor.id && (!before.held || actor.kind == ActorKind::Human) {
                store::notify_user(&tx, p, "task_assigned", Some(&id), &format!("New task for you: {}", before.title))?;
            }
        }
        if let Some(p) = &u.project_id {
            tx.execute("UPDATE tasks SET project_id=NULLIF(?2,''), updated_ms=?3 WHERE id=?1", params![id, p, now])?;
        }
        if let Some(g) = &u.goal_id {
            tx.execute("UPDATE tasks SET goal_id=NULLIF(?2,''), updated_ms=?3 WHERE id=?1", params![id, g, now])?;
        }
        if let Some(l) = &u.labels {
            let labels = serde_json::to_string(l).map_err(anyhow::Error::from)?;
            tx.execute("UPDATE tasks SET labels=?2, updated_ms=?3 WHERE id=?1", params![id, labels, now])?;
        }
        if let Some(p) = &u.priority {
            tx.execute("UPDATE tasks SET priority=?2, updated_ms=?3 WHERE id=?1", params![id, p, now])?;
        }
        if let Some(d) = u.due_ms {
            // 0 removes the due date; a new date gets its reminders again.
            tx.execute(
                "UPDATE tasks SET due_ms=NULLIF(?2, 0), updated_ms=?3,
                   reminded_before=CASE WHEN due_ms IS NULLIF(?2, 0) THEN reminded_before ELSE 0 END,
                   reminded_due=CASE WHEN due_ms IS NULLIF(?2, 0) THEN reminded_due ELSE 0 END
                 WHERE id=?1",
                params![id, d, now],
            )?;
        }
        let mut wakes = Vec::new();
        if let Some(d) = &u.handover {
            let from = department_or_404(&tx, &before.department_id)?.name;
            let to = department_or_404(&tx, d)?.name;
            tx.execute(
                "UPDATE tasks SET department_id=?2, triage=1, updated_ms=?3 WHERE id=?1",
                params![id, d, now],
            )?;
            let note = format!("Handed over from {from} to {to} by {}.", actor.name);
            store::insert_comment(&tx, &id, "system", Some(&actor.id), &note)?;
            audit::record(&tx, actor.who(), "task.handover", &id, &json!({"department": d}))?;
            // Handed onward before anyone took it: the previous inbox's card goes.
            tx.execute(
                "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='handover' AND resolved_ms IS NULL",
                params![id, now],
            )?;
            if let Some(lead) = announce_triage(&tx, &task_or_404(&tx, &id)?)? {
                wakes.push(domain::Wake { agent_id: lead, task_id: id.clone(), trigger: "triage" });
            }
        }
        let (status, gate_wake) = review_gate(&tx, &actor, &before, u.status.clone())?;
        if let Some(s) = status.as_deref().filter(|s| *s != before.status) {
            store::set_task_status(&tx, actor.who(), &id, s)?;
            wakes = domain::wakes_after_status(&tx, &id, s)?;
            wakes.extend(gate_wake);
            if before.status == "in_review" {
                tx.execute(
                    "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='review' AND resolved_ms IS NULL",
                    params![id, now],
                )?;
            }
            // Review after completion (spec §4): the agent that asked for this work checks it.
            if s == "done"
                && actor.kind == ActorKind::Human
                && domain::is_on(&tx, "review_after_completion", before.project_id.as_deref())?
            {
                let creator: Option<String> = tx
                    .query_row("SELECT created_by_id FROM tasks WHERE id=?1 AND created_by_kind='agent'", [&id], |r| r.get(0))
                    .optional()?
                    .flatten();
                if let Some(agent) = creator {
                    wakes.push(domain::Wake { agent_id: agent, task_id: id.clone(), trigger: "review" });
                }
            }
            if s == "cancelled" {
                domain::block_dependents_of_cancelled(&tx, actor.who(), &id)?;
            }
            // Nothing about a finished task waits for anyone any more.
            if matches!(s, "done" | "cancelled") {
                tx.execute(
                    "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND resolved_ms IS NULL
                       AND kind IN ('task_assigned', 'reminder', 'delivery_review', 'review', 'handover')",
                    params![id, now],
                )?;
                tx.execute("UPDATE tasks SET triage=0 WHERE id=?1", [&id])?;
            }
        }
        let detail = json!({
            "title": u.title, "assignee": u.assignee_agent_id, "project": u.project_id, "goal": u.goal_id,
            "labels": u.labels, "priority": u.priority, "due_ms": u.due_ms, "description_changed": u.description.is_some(),
        });
        audit::record(&tx, actor.who(), "task.update", &id, &detail)?;
        let waiting = domain::has_open_dependencies(&tx, &id)?;
        if read_before {
            store::mark_read(&tx, &actor.id, &id)?;
        }
        tx.commit()?;
        let after = task_or_404(c, &id)?;
        Ok((before, after, wakes, waiting))
    })
    .await?;
    // Kept results go along, so the task finds them where it lives now.
    if after.project_id != before.project_id {
        let _no_cleanup = st.sched.hold_starts().await;
        let (from, to) = (before.project_id.as_deref(), after.project_id.as_deref());
        if let Err(e) = st.sched.layout().move_kept_results(&after.id, from, to).await {
            tracing::warn!(task = %after.id, "moving kept results to the new project: {e:#}");
        }
    }
    // Any change of assignee (to an agent, a person or nobody) stops whoever worked on it before,
    // but not the agent that made the change (a lead triaging), nor an answer or a review.
    let reassigned =
        after.assignee_agent_id != before.assignee_agent_id || after.assignee_user_id != before.assignee_user_id;
    if reassigned {
        let keep = [after.assignee_agent_id.as_deref(), closer.as_deref()];
        st.sched
            .stop_task_runs(&after.id, |a, trigger| {
                keep.contains(&Some(a)) || matches!(trigger, "mention" | "agent_mention" | "mention_retry" | "review")
            })
            .await;
    }
    if matches!(after.status.as_str(), "done" | "cancelled") && after.status != before.status {
        st.sched
            .stop_task_runs(&after.id, |a, _| Some(a) == closer.as_deref())
            .await;
    }
    let reopened = after.status == "open" && before.status != "open";
    if let Some(a) = after
        .assignee_agent_id
        .as_deref()
        .filter(|_| (reassigned || reopened) && !waiting)
    {
        st.sched
            .enqueue(a, &after.id, if reassigned { "assignment" } else { "reopened" })
            .await?;
    }
    for w in wakes {
        st.sched.enqueue(&w.agent_id, &w.task_id, w.trigger).await?;
    }
    Ok(after)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewComment {
    body: String,
    /// Stop the assignee's running run first; the comment then wakes a run of its own (instead of
    /// going into the running one, spec §6.4).
    #[serde(default)]
    interrupt: bool,
}

#[derive(serde::Serialize)]
struct Posted {
    #[serde(flatten)]
    comment: store::Comment,
    /// Whether this comment resolved an open question on the task.
    answered: bool,
}

async fn create_comment(
    State(st): S,
    actor: Actor,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(n): Json<NewComment>,
) -> ApiResult<(StatusCode, Json<Posted>)> {
    // Only the front (which proved the front secret) may name the channel a person wrote from.
    let via = (actor.kind == ActorKind::Human && headers.get("x-hyperhq-via").is_some_and(|v| v == "telegram"))
        .then_some("telegram");
    let (comment, answered) = comment_via(&st, actor, id, n.body, via, n.interrupt).await?;
    Ok((StatusCode::CREATED, Json(Posted { comment, answered })))
}

pub(crate) async fn comment_as(st: &WorkerState, actor: Actor, id: String, body: String) -> ApiResult<store::Comment> {
    Ok(comment_via(st, actor, id, body, None, false).await?.0)
}

async fn comment_via(
    st: &WorkerState,
    actor: Actor,
    id: String,
    body: String,
    via: Option<&'static str>,
    interrupt: bool,
) -> ApiResult<(store::Comment, bool)> {
    if body.trim().is_empty() {
        return Err(bad("body is required"));
    }
    let mentioner = actor.clone();
    // How the agent reading it live is told who wrote it, as in its briefing.
    let author = match actor.kind {
        ActorKind::Agent => format!("@{}", actor.name),
        _ => actor.name.clone(),
    };
    let (task, comment, asker, answered, mentioned) = db(st, move |c| {
        let mut task = task_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, task.project_id.as_deref())?;
        // Like an edit: their own comment is no news to the writer, older news stays unread.
        let read_before = actor.kind == ActorKind::Human && !store::is_unread(c, &actor.id, &id)?;
        // The author is whoever is calling; clients cannot claim to be someone else.
        let (kind, author) = match actor.kind {
            ActorKind::Human => ("human", actor.id.clone()),
            ActorKind::Agent => ("agent", actor.id.clone()),
            ActorKind::ServiceKey => ("system", format!("key:{}", actor.id)),
            ActorKind::System => ("system", actor.id.clone()),
        };
        // Interrupting stops the assignee's run: the same right as its stop button.
        if interrupt && let Some(a) = task.assignee_agent_id.as_deref() {
            may_use_agent(c, &actor, a)?;
        }
        let tx = c.transaction()?;
        let comment = store::insert_comment(&tx, &id, kind, Some(&author), &body)?;
        let mut detail = match via {
            Some(v) => json!({"comment": comment.id, "via": v}),
            None => json!({"comment": comment.id}),
        };
        if interrupt {
            detail["interrupt"] = true.into();
        }
        audit::record(&tx, actor.who(), "comment.create", &id, &detail)?;
        // A person's comment answers the agent's open questions on this task.
        let (mut asker, mut answered) = (None, false);
        if actor.kind == ActorKind::Human {
            // A lead that asked while triaging, or a reviewer while reviewing, is not the assignee,
            // so the answer must wake it itself, with the trigger it asked under.
            asker = tx
                .query_row(
                    "SELECT r.agent_id, r.trigger FROM inbox i JOIN runs r ON r.id=i.run_id
                     WHERE i.task_id=?1 AND i.kind='question' AND i.resolved_ms IS NULL
                       AND r.trigger IN ('triage', 'review')",
                    [&id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;
            answered = tx.execute(
                "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='question' AND resolved_ms IS NULL",
                params![id, now_ms()],
            )? > 0;
            if answered {
                super::notify::reset_repeats(&tx, "question", &id)?;
            }
        }
        // @mentions name the agents on this task that the comment is meant for.
        let mut mentioned = Vec::new();
        for n in domain::mentions(&body) {
            // Someone else's personal agent cannot be pulled in by naming it.
            if let Some(agent) = tx
                .query_row("SELECT id FROM agents WHERE name=?1", [&n], |r| r.get::<_, String>(0))
                .optional()?
                && may_use_agent(&tx, &mentioner, &agent).is_ok()
            {
                mentioned.push(agent);
            }
        }
        // A person's follow-up reopens finished work, if its agent is who they are talking to.
        if actor.kind == ActorKind::Human
            && task.status == "done"
            && asker.is_none()
            && let Some(a) = task.assignee_agent_id.as_deref()
            && (answered || mentioned.is_empty() || mentioned.iter().any(|m| m == a))
        {
            store::set_task_status(&tx, actor.who(), &id, "open")?;
            task.status = "open".into();
        }
        if read_before {
            store::mark_read(&tx, &actor.id, &id)?;
        }
        tx.commit()?;
        Ok((task, comment, asker, answered, mentioned))
    })
    .await?;
    // A finished task stays finished for everyone but a person naming an agent (`done` only).
    let finished = matches!(task.status.as_str(), "done" | "cancelled");
    if task.status == "cancelled" || (finished && comment.author_kind != "human") {
        return Ok((comment, answered));
    }
    let asker = asker.filter(|(a, _)| task.assignee_agent_id.as_deref() != Some(a.as_str()));
    if let Some((a, trigger)) = asker.as_ref().filter(|_| !finished) {
        st.sched.enqueue(a, &task.id, trigger).await?;
    }
    let wrote = |agent: &str| comment.author_kind == "agent" && comment.author_id.as_deref() == Some(agent);
    // A person who answered no question and named only other agents is not talking to the
    // assignee; the mentioned agent's reply wakes it instead. Nor is one answering the reviewer,
    // which sends the task back with `open` if it needs more work.
    let reviewer_asked = asker.as_ref().is_some_and(|(_, t)| t == "review");
    let addressed_others = |a: &str| {
        comment.author_kind == "human"
            && !mentioned.iter().any(|m| m == a)
            && (reviewer_asked || (!answered && !mentioned.is_empty()))
    };
    // A new comment wakes the assignee, unless the assignee wrote it (spec §6.2).
    if let Some(a) = task
        .assignee_agent_id
        .as_deref()
        .filter(|a| !finished && !wrote(a) && !addressed_others(a))
    {
        // An agent's comment is not a person's answer: it must not wake a task waiting for one.
        let trigger = if comment.author_kind == "human" {
            "comment"
        } else {
            "agent_comment"
        };
        if interrupt {
            // The running run stops; the queued run starts once it has ended (one run per agent
            // and task) and resumes the session with this comment.
            st.sched.stop_task_runs(&task.id, |agent, _| agent != a).await;
            st.sched.enqueue(a, &task.id, trigger).await?;
        } else {
            st.sched.wake_for_comment(a, trigger, &comment, &author).await?;
        }
    }
    // @mentions wake the agents they name on this task.
    for a in mentioned {
        if !wrote(&a) && task.assignee_agent_id.as_deref() != Some(a.as_str()) {
            let trigger = if comment.author_kind == "human" {
                "mention"
            } else {
                "agent_mention"
            };
            st.sched.wake_for_comment(&a, trigger, &comment, &author).await?;
        }
    }
    Ok((comment, answered))
}

// ---- runs, inbox, audit -------------------------------------------------------------------------

/// A person clears a notice from their inbox. Shared items need company management; questions
/// and approvals are answered, not dismissed.
async fn dismiss_inbox(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        let row: Option<(Option<String>, String)> = c
            .query_row(
                "SELECT user_id, kind FROM inbox WHERE id=?1 AND resolved_ms IS NULL",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (user, kind) = row.ok_or_else(|| ApiError::NotFound(format!("inbox item {id}")))?;
        see(&actor, &Object::Inbox { to: user.as_deref() })?;
        if matches!(
            kind.as_str(),
            "question" | "approval" | "sudo" | "plan" | "delivery_review" | "agent_change"
        ) {
            return Err(bad("answer or decide this one instead"));
        }
        if user.is_none() {
            check(c, &actor, Permission::ManageCompany, None)?;
        }
        c.execute("UPDATE inbox SET resolved_ms=?2 WHERE id=?1", params![id, now_ms()])?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// The project a run's task belongs to, for permission checks.
fn run_project(c: &Connection, run_id: &str) -> ApiResult<(store::Run, Option<String>)> {
    let run = store::get_run(c, run_id)?.ok_or_else(|| ApiError::NotFound(format!("run {run_id}")))?;
    let project = match &run.task_id {
        Some(t) => store::get_task(c, t)?.and_then(|t| t.project_id),
        None => None,
    };
    Ok((run, project))
}

/// The run, for reading: it is seen as the task or the chat it belongs to.
fn seen_run(c: &Connection, actor: &Actor, run_id: &str) -> ApiResult<store::Run> {
    let run = store::get_run(c, run_id)?.ok_or_else(|| ApiError::NotFound(format!("run {run_id}")))?;
    match &run.task_id {
        Some(t) => drop(seen_task(c, actor, t)?),
        None => {
            let by: String = c
                .query_row(
                    "SELECT c.created_by FROM runs r JOIN chats c ON c.id=r.chat_id WHERE r.id=?1",
                    [run_id],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| ApiError::NotFound(format!("run {run_id}")))?;
            see(actor, &Object::Chat { by: &by })?;
        }
    }
    Ok(run)
}

async fn task_runs(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<Vec<serde_json::Value>>> {
    let sched = st.sched.clone();
    db(&st, move |c| {
        seen_task(c, &actor, &id)?;
        let mut out = Vec::new();
        for r in store::runs_for_task(c, &id)? {
            let mut v = serde_json::to_value(&r).map_err(anyhow::Error::from)?;
            if r.status == "queued" {
                let waiting = waiting_for_hosts(c, sched.hosts_board(), &r.agent_id, r.task_id.as_deref())?;
                if !waiting.is_empty() {
                    v["waiting_for_hosts"] = json!(waiting);
                }
                if let Some(label) = waiting_for_runner(c, &r.agent_id)? {
                    v["waiting_for_runner"] = json!(label);
                }
            }
            out.push(v);
        }
        Ok(Json(out))
    })
    .await
}

async fn get_run(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<store::Run>> {
    db(&st, move |c| Ok(Json(seen_run(c, &actor, &id)?))).await
}

/// The running runs: which visible agent works right now, with the run, its task, tokens so far
/// and last tool only for those who may see them (the status line and the agent list poll it).
async fn live_runs(State(st): S, actor: Actor) -> ApiResult<Json<Vec<serde_json::Value>>> {
    let sched = st.sched.clone();
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut out = Vec::new();
        for r in store::running_runs(c)? {
            let Some(seen) = run_seen(c, &actor, &r)? else {
                continue;
            };
            let p = seen.then(|| sched.progress(&r.id)).flatten();
            out.push(json!({
                "agent_id": r.agent_id,
                "kind": r.kind,
                "started_ms": r.started_ms,
                "run_id": seen.then_some(&r.id),
                "task_id": if seen { r.task_id.as_deref() } else { None },
                "tokens": p.as_ref().map(|p| p.0),
                "tool": p.and_then(|p| p.1),
            }));
        }
        Ok(Json(out))
    })
    .await
}

/// The queued runs in start order, with the same reading rules as `/live` (the dashboard polls it).
async fn queued_runs(State(st): S, actor: Actor) -> ApiResult<Json<Vec<serde_json::Value>>> {
    let sched = st.sched.clone();
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut out = Vec::new();
        for r in store::all_queued_runs(c)? {
            let Some(seen) = run_seen(c, &actor, &r)? else {
                continue;
            };
            let mut v = json!({
                "agent_id": r.agent_id,
                "kind": r.kind,
                "trigger": r.trigger,
                "created_ms": r.created_ms,
                "not_before_ms": r.not_before_ms,
                "run_id": seen.then_some(&r.id),
                "task_id": if seen { r.task_id.as_deref() } else { None },
            });
            let waiting = waiting_for_hosts(c, sched.hosts_board(), &r.agent_id, r.task_id.as_deref())?;
            if !waiting.is_empty() {
                v["waiting_for_hosts"] = json!(waiting);
            }
            if let Some(label) = waiting_for_runner(c, &r.agent_id)? {
                v["waiting_for_runner"] = json!(label);
            }
            out.push(v);
        }
        Ok(Json(out))
    })
    .await
}

#[derive(Deserialize)]
struct TimelineQuery {
    from: Option<i64>,
    to: Option<i64>,
}

/// The widest range the timeline reads: its longest switch is 30 days.
const TIMELINE_MAX_MS: i64 = 32 * 86_400_000;

/// Runs and people's decisions between `from` and `to` (default: the last day) for the dashboard's
/// timeline. Runs follow the rules of `/live`; a decision shows when its task may be seen (an agent
/// change without a task: its agent).
async fn timeline(State(st): S, actor: Actor, Query(q): Query<TimelineQuery>) -> ApiResult<Json<serde_json::Value>> {
    let to = q.to.unwrap_or_else(now_ms);
    let from = q.from.unwrap_or(to - 86_400_000);
    if from >= to || to - from > TIMELINE_MAX_MS {
        return Err(bad("from must be before to, at most 32 days apart"));
    }
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut runs = Vec::new();
        for t in store::timeline_runs(c, from, to)? {
            let Some(seen) = run_seen(c, &actor, &t.run)? else {
                continue;
            };
            let r = &t.run;
            runs.push(json!({
                "agent_id": r.agent_id,
                "kind": r.kind,
                "status": r.status,
                "outcome": r.outcome,
                "started_ms": r.started_ms,
                "ended_ms": r.ended_ms,
                "wait_end_ms": t.wait_end_ms,
                "run_id": seen.then_some(&r.id),
                "task_id": if seen { r.task_id.as_deref() } else { None },
                "chat_id": if seen { t.chat_id.as_deref() } else { None },
            }));
        }
        let mut decisions = Vec::new();
        for d in store::timeline_decisions(c, from, to)? {
            let shown = match (&d.task_id, &d.agent_id) {
                (Some(task), _) => match seen_task(c, &actor, task) {
                    Ok(_) => true,
                    Err(ApiError::Internal(e)) => return Err(ApiError::Internal(e)),
                    Err(_) => false,
                },
                (None, Some(agent)) => visible(&actor, &Object::Agent(agent)),
                (None, None) => false,
            };
            if shown {
                decisions.push(d);
            }
        }
        Ok(Json(json!({ "runs": runs, "decisions": decisions })))
    })
    .await
}

/// None when the run's agent is hidden from the reader; else whether they may see the run and its
/// task (someone else's chat: no).
fn run_seen(c: &Connection, actor: &Actor, r: &store::Run) -> ApiResult<Option<bool>> {
    if !visible(actor, &Object::Agent(&r.agent_id)) {
        return Ok(None);
    }
    match seen_run(c, actor, &r.id) {
        Ok(_) => Ok(Some(true)),
        Err(ApiError::Internal(e)) => Err(ApiError::Internal(e)),
        Err(_) => Ok(Some(false)),
    }
}

#[derive(Deserialize)]
struct EventsQuery {
    after: Option<i64>,
    limit: Option<i64>,
}

async fn run_events(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Query(q): Query<EventsQuery>,
) -> ApiResult<Json<Vec<store::RunEvent>>> {
    let (after, limit) = (q.after.unwrap_or(-1), q.limit.unwrap_or(500).clamp(1, 5000));
    db(&st, move |c| {
        seen_run(c, &actor, &id)?;
        Ok(Json(store::events_after(c, &id, after, limit)?))
    })
    .await
}

async fn stop_run(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let rid = id.clone();
    let (run, actor) = db(&st, move |c| {
        let (run, project) = run_project(c, &rid)?;
        check(c, &actor, Permission::WriteTasks, project.as_deref())?;
        may_use_agent(c, &actor, &run.agent_id)?;
        Ok((run, actor))
    })
    .await?;
    if !st.sched.stop_run(&id, StopReason::User).await {
        return Err(ApiError::NotFound(format!("no running run {id}")));
    }
    // Recorded only once the stop was actually sent.
    db(&st, move |c| {
        let tx = c.transaction()?;
        audit::record(&tx, actor.who(), "run.stop", &id, &json!({}))?;
        // A person stopping the assignee's run blocks the task for them, as a failed run does;
        // otherwise it would sit in progress with nothing running.
        if actor.kind == ActorKind::Human
            && let Some(tid) = &run.task_id
            && let Some(task) = store::get_task(&tx, tid)?
            && task.assignee_agent_id.as_deref() == Some(run.agent_id.as_str())
            && !matches!(task.status.as_str(), "done" | "cancelled" | "blocked")
        {
            let agent: String = tx.query_row("SELECT name FROM agents WHERE id=?1", [&run.agent_id], |r| r.get(0))?;
            store::set_task_status(&tx, actor.who(), tid, "blocked")?;
            let note = format!(
                "Run stopped by {}. Set the task back to open (or comment) to let @{agent} continue.",
                actor.name
            );
            store::insert_comment(&tx, tid, "system", Some(&actor.id), &note)?;
        }
        tx.commit()?;
        Ok(StatusCode::ACCEPTED)
    })
    .await
}

async fn inbox(State(st): S, actor: Actor) -> ApiResult<Json<Vec<store::InboxItem>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        // A person sees their own items and the shared ones (spec §12: "waiting for me").
        let mut all = store::open_inbox(c)?;
        all.retain(|i| {
            visible(
                &actor,
                &Object::Inbox {
                    to: i.user_id.as_deref(),
                },
            )
        });
        Ok(Json(all))
    })
    .await
}

#[derive(Deserialize)]
struct AuditQuery {
    after: Option<i64>,
    /// Reads backwards instead: the 200 entries before this sequence number, newest first.
    before: Option<i64>,
}

async fn audit_log(State(st): S, actor: Actor, Query(q): Query<AuditQuery>) -> ApiResult<Json<Vec<audit::Entry>>> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        Ok(Json(match q.before {
            Some(b) => audit::before(c, b, 200)?,
            None => audit::after(c, q.after.unwrap_or(0), 1000)?,
        }))
    })
    .await
}

// ---- documents (spec §4, §10) ------------------------------------------------------------------

use super::documents::{self, DocError};

impl From<DocError> for ApiError {
    fn from(e: DocError) -> Self {
        match e {
            DocError::NotFound => ApiError::NotFound("document".into()),
            DocError::Invalid(m) => ApiError::BadRequest(m),
            DocError::Conflict { current } => ApiError::Conflict(format!(
                "the document changed meanwhile (now revision {current}); reload, merge and save again"
            )),
            DocError::Db(e) => ApiError::Internal(e),
        }
    }
}

/// Documents can be switched off per company or project (spec §4).
pub(crate) fn documents_on(c: &Connection, project: Option<&str>) -> ApiResult<()> {
    if domain::setting(c, "documents", project)? == "off" {
        return Err(bad("documents are switched off here"));
    }
    Ok(())
}

pub(crate) fn document_or_404(c: &Connection, id: &str) -> ApiResult<documents::Document> {
    documents::get(c, id)?.ok_or_else(|| ApiError::NotFound(format!("document {id}")))
}

/// The document, for reading.
pub(crate) fn seen_document(c: &Connection, actor: &Actor, id: &str) -> ApiResult<documents::Document> {
    let d = document_or_404(c, id)?;
    let project = d.project_id.as_deref();
    see(actor, &Object::Document { project })?;
    Ok(d)
}

pub(crate) fn seen_documents(actor: &Actor, mut all: Vec<documents::Summary>) -> Vec<documents::Summary> {
    all.retain(|d| {
        let project = d.project_id.as_deref();
        visible(actor, &Object::Document { project })
    });
    all
}

#[derive(Deserialize)]
struct DocQuery {
    q: Option<String>,
}

async fn list_documents(
    State(st): S,
    actor: Actor,
    Query(q): Query<DocQuery>,
) -> ApiResult<Json<Vec<documents::Summary>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let all = match q.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => documents::search(c, q, 100)?,
            None => documents::list(c)?,
        };
        Ok(Json(seen_documents(&actor, all)))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewDocument {
    title: String,
    #[serde(default)]
    body: String,
    project_id: Option<String>,
}

async fn create_document(
    State(st): S,
    actor: Actor,
    Json(n): Json<NewDocument>,
) -> ApiResult<(StatusCode, Json<documents::Document>)> {
    db(&st, move |c| {
        let project = n.project_id.as_deref().filter(|p| !p.is_empty());
        if let Some(p) = project {
            domain::get_project(c, p)?.ok_or_else(|| ApiError::NotFound(format!("project {p}")))?;
        }
        check(c, &actor, Permission::WriteTasks, project)?;
        documents_on(c, project)?;
        let tx = c.transaction()?;
        let d = documents::create(&tx, project, &n.title, &n.body, actor.who())?;
        audit::record(&tx, actor.who(), "document.create", &d.id, &json!({"title": d.title}))?;
        tx.commit()?;
        Ok((StatusCode::CREATED, Json(d)))
    })
    .await
}

async fn get_document(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| {
        let d = seen_document(c, &actor, &id)?;
        let comments = documents::comments(c, &id)?;
        let tasks: Vec<serde_json::Value> = documents::tasks_of(c, &id)?
            .into_iter()
            .map(|(id, title)| json!({"id": id, "title": title}))
            .collect();
        Ok(Json(json!({ "document": d, "comments": comments, "tasks": tasks })))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentEdit {
    title: Option<String>,
    body: String,
    base_revision: i64,
}

async fn update_document(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(e): Json<DocumentEdit>,
) -> ApiResult<Json<documents::Document>> {
    db(&st, move |c| {
        let d = document_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, d.project_id.as_deref())?;
        documents_on(c, d.project_id.as_deref())?;
        let tx = c.transaction()?;
        let d = documents::update(&tx, &id, e.title.as_deref(), &e.body, e.base_revision, actor.who())?;
        audit::record(
            &tx,
            actor.who(),
            "document.update",
            &id,
            &json!({"revision": d.revision}),
        )?;
        tx.commit()?;
        Ok(Json(d))
    })
    .await
}

async fn document_revisions(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<documents::Revision>>> {
    db(&st, move |c| {
        seen_document(c, &actor, &id)?;
        Ok(Json(documents::revisions(c, &id)?))
    })
    .await
}

async fn document_revision(
    State(st): S,
    actor: Actor,
    Path((id, rev)): Path<(String, i64)>,
) -> ApiResult<Json<documents::Revision>> {
    db(&st, move |c| {
        seen_document(c, &actor, &id)?;
        documents::revision(c, &id, rev)?
            .map(Json)
            .ok_or_else(|| ApiError::NotFound(format!("revision {rev}")))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PassageComment {
    quote: String,
    body: String,
}

async fn comment_document(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(p): Json<PassageComment>,
) -> ApiResult<(StatusCode, Json<documents::Comment>)> {
    db(&st, move |c| {
        let d = document_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, d.project_id.as_deref())?;
        let tx = c.transaction()?;
        let cm = documents::add_comment(&tx, &id, &p.quote, &p.body, actor.who())?;
        audit::record(&tx, actor.who(), "document.comment", &id, &json!({"comment": cm.id}))?;
        tx.commit()?;
        Ok((StatusCode::CREATED, Json(cm)))
    })
    .await
}

async fn resolve_document_comment(
    State(st): S,
    actor: Actor,
    Path((id, cid)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        let d = document_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, d.project_id.as_deref())?;
        if !documents::resolve_comment(c, &id, &cid)? {
            return Err(ApiError::NotFound(format!("open comment {cid}")));
        }
        audit::record(
            c,
            actor.who(),
            "document.resolve_comment",
            &id,
            &json!({"comment": cid}),
        )?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attach {
    document_id: String,
}

async fn attach_document(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(a): Json<Attach>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        let task = task_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, task.project_id.as_deref())?;
        // Attaching shows the page to everyone on the task, so it must be readable already.
        let d = seen_document(c, &actor, &a.document_id)?;
        documents::attach(c, &id, &d.id)?;
        audit::record(c, actor.who(), "task.attach_document", &id, &json!({"document": d.id}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn detach_document(State(st): S, actor: Actor, Path((id, doc)): Path<(String, String)>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        let task = task_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, task.project_id.as_deref())?;
        if !documents::detach(c, &id, &doc)? {
            return Err(ApiError::NotFound(format!("document {doc} on task {id}")));
        }
        audit::record(c, actor.who(), "task.detach_document", &id, &json!({"document": doc}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ---- templates and personal agents (spec §11, §4) ---------------------------------------------

use super::templates;

fn source_or_404(c: &Connection, id: &str) -> ApiResult<templates::Source> {
    templates::get(c, id)?.ok_or_else(|| ApiError::NotFound(format!("template source {id}")))
}

async fn list_template_sources(State(st): S, actor: Actor) -> ApiResult<Json<Vec<templates::Source>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        Ok(Json(templates::list(c)?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewSource {
    name: String,
    url: String,
    commit: String,
}

async fn add_template_source(
    State(st): S,
    actor: Actor,
    Json(n): Json<NewSource>,
) -> ApiResult<(StatusCode, Json<templates::Source>)> {
    let a = actor.clone();
    db(&st, move |c| check(c, &a, Permission::ManageCompany, None)).await?;
    let id = templates::new_source_id();
    let auth = source_auth(&st, &n.url).await?;
    templates::fetch(&st.sched.layout(), &id, &n.url, &n.commit, auth.as_ref())
        .await
        .map_err(|e| bad(format!("{e:#}")))?;
    db(&st, move |c| {
        let tx = c.transaction()?;
        let s = templates::insert(&tx, &id, &n.name, &n.url, &n.commit).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(
            &tx,
            actor.who(),
            "template_source.add",
            &s.id,
            &json!({"url": s.url, "commit": s.commit}),
        )?;
        tx.commit()?;
        Ok((StatusCode::CREATED, Json(s)))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    commit: String,
}

/// Fetches the source and shows what moving to `commit` changes, without changing anything.
async fn preview_template_source(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(p): Json<Pin>,
) -> ApiResult<Json<serde_json::Value>> {
    let source = db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        source_or_404(c, &id)
    })
    .await?;
    let layout = st.sched.layout();
    let fail = |e: anyhow::Error| bad(format!("{e:#}"));
    let auth = source_auth(&st, &source.url).await?;
    templates::fetch(&layout, &source.id, &source.url, &p.commit, auth.as_ref())
        .await
        .map_err(fail)?;
    let diff = templates::diff(&layout, &source.id, &source.commit, &p.commit)
        .await
        .map_err(fail)?;
    let files = templates::files(&layout, &source.id, &p.commit).await.map_err(fail)?;
    Ok(Json(
        json!({"from": source.commit, "to": p.commit, "diff": diff, "files": files}),
    ))
}

/// Moves the source to `commit` (after the person saw the preview).
async fn pin_template_source(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(p): Json<Pin>,
) -> ApiResult<Json<templates::Source>> {
    let a = actor.clone();
    let source = db(&st, move |c| {
        check(c, &a, Permission::ManageCompany, None)?;
        source_or_404(c, &id)
    })
    .await?;
    let auth = source_auth(&st, &source.url).await?;
    templates::fetch(&st.sched.layout(), &source.id, &source.url, &p.commit, auth.as_ref())
        .await
        .map_err(|e| bad(format!("{e:#}")))?;
    db(&st, move |c| {
        let tx = c.transaction()?;
        templates::pin(&tx, &source.id, &p.commit)?;
        audit::record(
            &tx,
            actor.who(),
            "template_source.pin",
            &source.id,
            &json!({"from": source.commit, "to": p.commit}),
        )?;
        tx.commit()?;
        Ok(Json(source_or_404(c, &source.id)?))
    })
    .await
}

/// The company's GitHub token for a template source on `https://github.com/` (sources have no
/// secret of their own), so a private source can be fetched.
async fn source_auth(st: &WorkerState, url: &str) -> ApiResult<Option<super::workspace::RepoAuth>> {
    let (vault, url) = (st.sched.vault().cloned(), url.to_owned());
    db(st, move |c| {
        Ok(super::workspace::repo_auth(c, vault.as_deref(), &url, None)?)
    })
    .await
}

/// The template's text; fetches the source only if this worker has no copy of it yet (reading is
/// open to every member; a network fetch is not something they can trigger at will).
async fn template_text(st: &WorkerState, source: &templates::Source, path: &str) -> ApiResult<String> {
    let layout = st.sched.layout();
    let fail = |e: anyhow::Error| bad(format!("{e:#}"));
    if !templates::has_copy(&layout, &source.id) {
        let auth = source_auth(st, &source.url).await?;
        templates::fetch(&layout, &source.id, &source.url, &source.commit, auth.as_ref())
            .await
            .map_err(fail)?;
    }
    templates::read(&layout, &source.id, &source.commit, path)
        .await
        .map_err(fail)
}

async fn list_templates(State(st): S, actor: Actor) -> ApiResult<Json<Vec<templates::Template>>> {
    let sources = db(&st, move |c| {
        see(&actor, &Object::Company)?;
        Ok(templates::list(c)?)
    })
    .await?;
    let layout = st.sched.layout();
    let mut out = Vec::new();
    for s in sources {
        // A source that cannot be read right now is left out rather than failing the list.
        let Ok(paths) = templates::files(&layout, &s.id, &s.commit).await else {
            continue;
        };
        for path in paths.into_iter().take(200) {
            let front = templates::show(&layout, &s.id, &s.commit, &path)
                .await
                .ok()
                .and_then(|t| agents::parse(&t).ok())
                .map(|d| d.front);
            let (sid, p) = (s.id.clone(), path.clone());
            let personal = db(&st, move |c| Ok(templates::approved(c, &sid, &p)?)).await?;
            out.push(templates::Template {
                source_id: s.id.clone(),
                source: s.name.clone(),
                path,
                name: front.as_ref().map(|f| f.name.clone()),
                description: front.map(|f| f.description).filter(|d| !d.is_empty()),
                personal,
            });
        }
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
struct TemplatePath {
    path: String,
}

async fn get_template(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Query(q): Query<TemplatePath>,
) -> ApiResult<Response> {
    let source = db(&st, move |c| {
        see(&actor, &Object::Company)?;
        source_or_404(c, &id)
    })
    .await?;
    let text = template_text(&st, &source, &q.path).await?;
    Ok(([("content-type", "text/plain; charset=utf-8")], text).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    path: String,
    personal: bool,
}

/// An admin lets people create personal agents from a template (or stops it).
async fn approve_template(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(a): Json<Approval>,
) -> ApiResult<StatusCode> {
    let who = actor.clone();
    let source = db(&st, move |c| {
        check(c, &who, Permission::ManageCompany, None)?;
        source_or_404(c, &id)
    })
    .await?;
    template_text(&st, &source, &a.path).await?;
    db(&st, move |c| {
        templates::set_approved(c, &source.id, &a.path, a.personal)?;
        audit::record(
            c,
            actor.who(),
            "template.personal",
            &source.id,
            &json!({"path": a.path, "personal": a.personal}),
        )?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FromTemplate {
    source_id: String,
    path: String,
    name: Option<String>,
    #[serde(default)]
    personal: bool,
    department_id: Option<String>,
}

/// A company agent from any template (agent managers), or a personal agent from an approved
/// template within the company's limits (any member, spec §4).
async fn agent_from_template(
    State(st): S,
    actor: Actor,
    Json(f): Json<FromTemplate>,
) -> ApiResult<(StatusCode, Json<store::Agent>)> {
    let (sid, a) = (f.source_id.clone(), actor.clone());
    let source = db(&st, move |c| {
        check(
            c,
            &a,
            if f.personal {
                Permission::WriteTasks
            } else {
                Permission::ManageAgents
            },
            None,
        )?;
        source_or_404(c, &sid)
    })
    .await?;
    let text = template_text(&st, &source, &f.path).await?;
    let mut doc = agents::parse(&text).map_err(|e| bad(format!("template {}: {e}", f.path)))?;
    if let Some(n) = f.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        doc.front.name = n.to_owned();
    }
    let origin = format!("{}@{}:{}", source.name, source.commit, f.path);
    db(&st, move |c| {
        let tx = c.transaction()?;
        if f.personal {
            if actor.kind != ActorKind::Human {
                return Err(ApiError::Forbidden);
            }
            if doc.front.permission_mode == store::PermissionMode::Bypass {
                return Err(bad("a personal agent cannot run in bypass"));
            }
            if !domain::is_on(&tx, "personal_agents", None)? {
                return Err(bad("personal agents are switched off in this company"));
            }
            if !templates::approved(&tx, &source.id, &f.path)? {
                return Err(bad("this template is not approved for personal agents"));
            }
            let max: i64 = domain::setting(&tx, "personal_agents_per_person", None)?
                .parse()
                .unwrap_or(0);
            let owned: i64 = tx.query_row("SELECT COUNT(*) FROM agents WHERE owner_user_id=?1", [&actor.id], |r| {
                r.get(0)
            })?;
            if owned >= max {
                return Err(bad(format!("you have {owned} personal agents; the limit is {max}")));
            }
            let cap: u64 = domain::setting(&tx, "personal_agent_monthly_tokens", None)?
                .parse()
                .unwrap_or(0);
            let wanted = doc.front.budget.as_ref().and_then(|b| b.monthly_tokens).unwrap_or(cap);
            doc.front.budget = Some(agents::Budget {
                monthly_tokens: Some(wanted.min(cap)),
            });
            // A personal agent sits outside the org chart.
            doc.front.reports_to = None;
        }
        if let Some(d) = &f.department_id {
            department_or_404(&tx, d)?;
            // A personal agent belongs to one of its person's departments, as when it is moved.
            if f.personal && !departments::of_user(&tx, &actor.id)?.contains(d) {
                return Err(bad("a personal agent belongs to one of your departments"));
            }
        }
        let agent = agents::save_in(&tx, None, &doc, actor.who(), f.department_id.as_deref()).map_err(save_error)?;
        let owner = f.personal.then(|| actor.id.clone());
        tx.execute(
            "UPDATE agents SET owner_user_id=?2, template=?3 WHERE id=?1",
            params![agent.id, owner, origin],
        )?;
        audit::record(
            &tx,
            actor.who(),
            "agent.from_template",
            &agent.id,
            &json!({"template": origin, "personal": f.personal}),
        )?;
        tx.commit()?;
        Ok((
            StatusCode::CREATED,
            Json(store::get_agent(c, &agent.id)?.expect("just saved")),
        ))
    })
    .await
}

/// Only its person (or an agent manager), and the agent itself, give a personal agent work.
pub(crate) fn may_use_agent(c: &Connection, actor: &Actor, agent_id: &str) -> ApiResult<()> {
    let owner: Option<String> = c
        .query_row("SELECT owner_user_id FROM agents WHERE id=?1", [agent_id], |r| r.get(0))
        .optional()?
        .flatten();
    let Some(owner) = owner else { return Ok(()) };
    let ok = match actor.kind {
        ActorKind::Human => actor.id == owner || actor.can(Permission::ManageAgents, None),
        ActorKind::Agent => actor.id == agent_id,
        _ => false,
    };
    if ok { Ok(()) } else { Err(ApiError::Forbidden) }
}

// ---- Nextcloud Deck mirror (spec §4) -----------------------------------------------------------

use super::nextcloud;

async fn get_nextcloud(State(st): S, actor: Actor) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let boards: Vec<serde_json::Value> = nextcloud::boards(c)?
            .into_iter()
            .map(|(p, m)| json!({"project_id": p, "board_id": m.board_id, "stacks": m.stacks}))
            .collect();
        let folders: Vec<serde_json::Value> = nextcloud::folders(c)?
            .into_iter()
            .map(|(p, path)| json!({"project_id": p, "path": path}))
            .collect();
        Ok(Json(
            json!({"config": nextcloud::config(c)?, "boards": boards, "folders": folders,
                       "password_secret": nextcloud::PASSWORD_SECRET}),
        ))
    })
    .await
}

async fn put_nextcloud(State(st): S, actor: Actor, Json(cfg): Json<nextcloud::Config>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        nextcloud::set_config(c, Some(&cfg)).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(
            c,
            actor.who(),
            "nextcloud.set",
            "nextcloud",
            &json!({"url": cfg.url, "user": cfg.user}),
        )?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn delete_nextcloud(State(st): S, actor: Actor) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        nextcloud::set_config(c, None)?;
        audit::record(c, actor.who(), "nextcloud.remove", "nextcloud", &json!({}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderMap {
    project_id: Option<String>,
    /// `None` stops mirroring this scope.
    path: Option<String>,
}

/// Mirrors the documents of a project (or the company-wide ones) to a Nextcloud folder.
async fn put_nextcloud_folder(State(st): S, actor: Actor, Json(f): Json<FolderMap>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if let Some(p) = &f.project_id {
            domain::get_project(c, p)?.ok_or_else(|| ApiError::NotFound(format!("project {p}")))?;
        }
        nextcloud::set_folder(c, f.project_id.as_deref(), f.path.as_deref()).map_err(|e| bad(format!("{e:#}")))?;
        let scope = f.project_id.as_deref().unwrap_or("company");
        audit::record(c, actor.who(), "nextcloud.folder", scope, &json!({"path": f.path}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn put_deck_board(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(m): Json<nextcloud::BoardMap>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        domain::get_project(c, &id)?.ok_or_else(|| ApiError::NotFound(format!("project {id}")))?;
        check(c, &actor, Permission::ManageCompany, None)?;
        nextcloud::set_board(c, &id, Some(&m)).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(c, actor.who(), "nextcloud.board", &id, &json!({"board": m.board_id}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn delete_deck_board(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        nextcloud::set_board(c, &id, None)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// Runs one mirror pass now (instead of waiting for the next minute).
async fn sync_nextcloud(State(st): S, actor: Actor) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| check(c, &actor, Permission::ManageCompany, None)).await?;
    match nextcloud::sync(&st).await {
        Ok(Some(n)) => Ok(Json(json!({"changed": n}))),
        Ok(None) => Err(bad("the Nextcloud mirror is not set up")),
        Err(e) => Err(bad(format!("{e:#}"))),
    }
}

// ---- approval gates (spec §7) -----------------------------------------------------------------

use super::gates;

async fn list_gates(State(st): S, actor: Actor) -> ApiResult<Json<Vec<gates::Gate>>> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        Ok(Json(gates::list(c)?))
    })
    .await
}

async fn put_gate(
    State(st): S,
    actor: Actor,
    Path(name): Path<String>,
    Json(g): Json<gates::Gate>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if g.name != name {
            return Err(bad("the name in the body must match the path"));
        }
        gates::save(c, &g).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(c, actor.who(), "gate.set", &name, &json!({"url": g.url}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn delete_gate(State(st): S, actor: Actor, Path(name): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if !gates::delete(c, &name)? {
            return Err(ApiError::NotFound(format!("gate {name}")));
        }
        audit::record(c, actor.who(), "gate.delete", &name, &json!({}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn list_gate_requests(State(st): S, actor: Actor) -> ApiResult<Json<Vec<gates::Request>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut out = Vec::new();
        for r in gates::requests(c, false)? {
            if seen_task(c, &actor, &r.task_id).is_ok() {
                out.push(r);
            }
        }
        Ok(Json(out))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GateDecision {
    approve: bool,
    reason: Option<String>,
}

/// A person decides a gate request in the inbox, where the gate allows it; the gate stays the
/// authority, so its answer (read right after) is what counts.
async fn decide_gate_request(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(d): Json<GateDecision>,
) -> ApiResult<StatusCode> {
    if actor.kind != ActorKind::Human {
        return Err(ApiError::Forbidden);
    }
    // One decision at a time, held until the gate's answer is applied: two people deciding the
    // same request at once would otherwise both pass the "pending" check below.
    static DECIDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _deciding = DECIDING.lock().await;
    let vault = st.sched.vault().cloned();
    let a = actor.clone();
    let (req, gate, token) = db(&st, move |c| {
        let req = gates::get_request(c, &id)?.ok_or_else(|| ApiError::NotFound(format!("gate request {id}")))?;
        let task = task_or_404(c, &req.task_id)?;
        // Elevated access is the company's call, not any project member's.
        check(c, &a, Permission::ManageCompany, task.project_id.as_deref())?;
        if req.state != "pending" {
            return Err(bad("this request was already decided"));
        }
        if !req.decidable {
            return Err(bad("this request is decided at the gate itself"));
        }
        let gate = gates::get(c, &req.gate)?.ok_or_else(|| bad("the gate was removed"))?;
        let token = gates::token(c, vault.as_deref(), &gate).map_err(|e| bad(format!("{e:#}")))?;
        Ok((req, gate, token))
    })
    .await?;
    gates::decide(
        &gate,
        &token,
        &req.gate_id,
        d.approve,
        &format!("{} ({})", actor.name, actor.id),
        d.reason.as_deref(),
    )
    .await
    .map_err(|e| bad(format!("the gate refused: {e:#}")))?;
    let rid = req.id.clone();
    db(&st, move |c| {
        audit::record(c, actor.who(), "gate.decide", &rid, &json!({"approve": d.approve}))?;
        Ok(())
    })
    .await?;
    gates::refresh(&st.sched, req).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- mail drafts (spec §7 hard lock) ----------------------------------------------------------

use super::mail;

async fn list_mails(State(st): S, actor: Actor) -> ApiResult<Json<Vec<mail::Mail>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut out = Vec::new();
        for m in mail::list(c)? {
            if seen_task(c, &actor, &m.task_id).is_ok() {
                out.push(m);
            }
        }
        Ok(Json(out))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MailDecision {
    send: bool,
}

/// A person sends an agent's draft (over the company's SMTP access) or discards it.
async fn decide_mail(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(d): Json<MailDecision>,
) -> ApiResult<Json<mail::Mail>> {
    if actor.kind != ActorKind::Human {
        return Err(ApiError::Forbidden);
    }
    let vault = st.sched.vault().cloned();
    let (a, i) = (actor.clone(), id.clone());
    // Claim the draft first, so two people clicking at once never send it twice.
    let (m, smtp) = db(&st, move |c| {
        let m = mail::get(c, &i)?.ok_or_else(|| ApiError::NotFound(format!("mail {i}")))?;
        let task = task_or_404(c, &m.task_id)?;
        check(c, &a, Permission::WriteTasks, task.project_id.as_deref())?;
        may_use_agent(c, &a, &m.agent_id)?;
        if m.status != "draft" {
            return Err(bad("this mail was already decided"));
        }
        if !d.send {
            mail::decide(c, &i, "discarded", &a.id, None)?;
            return Ok((m, None));
        }
        let who = a.who();
        let secret = |name: &str| -> ApiResult<String> {
            vault
                .as_ref()
                .and_then(|v| v.read(c, name, who).transpose())
                .transpose()?
                .ok_or_else(|| bad(format!("set the company secret {name} to send mail")))
        };
        let smtp = (secret("MAIL_SMTP_URL")?, secret("MAIL_FROM")?);
        if !mail::decide(c, &i, "sending", &a.id, None)? {
            return Err(bad("this mail was already decided"));
        }
        Ok((m, Some(smtp)))
    })
    .await?;
    let outcome = match &smtp {
        Some((url, from)) => mail::send(url, from, &m)
            .await
            .map(|_| "sent")
            .map_err(|e| format!("{e:#}")),
        None => Ok("discarded"),
    };
    let (a, mid, tid, to) = (actor.clone(), m.id.clone(), m.task_id.clone(), m.to.join(", "));
    db(&st, move |c| {
        let tx = c.transaction()?;
        let note = match &outcome {
            Ok("sent") => {
                mail::decide(&tx, &mid, "sent", &a.id, None)?;
                format!("Mail sent to {to} by {}.", a.name)
            }
            Ok(_) => format!("Mail draft discarded by {}.", a.name),
            // A failed send goes back to a draft that can be sent again.
            Err(e) => {
                tx.execute("UPDATE mails SET status='draft', error=?2 WHERE id=?1", params![mid, e])?;
                format!("Sending the mail failed: {e}")
            }
        };
        store::insert_comment(&tx, &tid, "system", Some(&a.id), &note)?;
        let drafts: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM mails WHERE task_id=?1 AND status='draft')",
            [&tid],
            |r| r.get(0),
        )?;
        if !drafts {
            tx.execute(
                "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='mail' AND resolved_ms IS NULL",
                params![tid, now_ms()],
            )?;
        }
        audit::record(
            &tx,
            a.who(),
            "mail.decide",
            &mid,
            &json!({"send": d.send, "ok": outcome.is_ok()}),
        )?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    let id2 = id.clone();
    let m = db(&st, move |c| Ok(mail::get(c, &id2)?))
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("mail {id}")))?;
    if let Some(e) = &m.error
        && m.status == "draft"
    {
        return Err(bad(format!("sending failed: {e}")));
    }
    Ok(Json(m))
}

// ---- skills (spec §9) --------------------------------------------------------------------------

use super::skills;

async fn list_skills(State(st): S, actor: Actor) -> ApiResult<Json<Vec<skills::Skill>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        Ok(Json(skills::list(c)?))
    })
    .await
}

async fn get_skill(State(st): S, actor: Actor, Path(name): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let files = skills::files(c, &name)?;
        if files.is_empty() {
            return Err(ApiError::NotFound(format!("skill {name}")));
        }
        Ok(Json(json!({"name": name, "files": files})))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillBody {
    files: std::collections::BTreeMap<String, String>,
}

/// `?create=true`: only a new one; saving under a name in use would replace that one whole.
#[derive(Deserialize)]
struct CreateQuery {
    #[serde(default)]
    create: bool,
}

async fn put_skill(
    State(st): S,
    actor: Actor,
    Path(name): Path<String>,
    Query(q): Query<CreateQuery>,
    Json(b): Json<SkillBody>,
) -> ApiResult<Json<skills::Skill>> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageAgents, None)?;
        let tx = c.transaction()?;
        let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM skills WHERE name=?1)", [&name], |r| {
            r.get(0)
        })?;
        if q.create && exists {
            return Err(ApiError::Conflict(format!("a skill named {name} exists")));
        }
        let s = skills::save(&tx, &name, &b.files).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(&tx, actor.who(), "skill.set", &name, &json!({"files": b.files.len()}))?;
        tx.commit()?;
        Ok(Json(s))
    })
    .await
}

async fn delete_skill(State(st): S, actor: Actor, Path(name): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageAgents, None)?;
        if !skills::delete(c, &name)? {
            return Err(ApiError::NotFound(format!("skill {name}")));
        }
        audit::record(c, actor.who(), "skill.delete", &name, &json!({}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ---- connectors (spec §9) ---------------------------------------------------------------------

use super::connectors;

/// Everyone sees which connectors exist; only company managers see how they are set up.
async fn list_connectors(State(st): S, actor: Actor) -> ApiResult<Json<Vec<serde_json::Value>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let full = actor.can(Permission::ManageCompany, None);
        Ok(Json(
            connectors::list(c)?
                .into_iter()
                .map(|k| {
                    if full {
                        json!(k)
                    } else {
                        json!({"name": k.name, "kind": k.kind})
                    }
                })
                .collect(),
        ))
    })
    .await
}

async fn put_connector(
    State(st): S,
    actor: Actor,
    Path(name): Path<String>,
    Query(q): Query<CreateQuery>,
    Json(k): Json<connectors::Connector>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if k.name != name {
            return Err(bad("the name in the body must match the path"));
        }
        let tx = c.transaction()?;
        if q.create && connectors::get(&tx, &name)?.is_some() {
            return Err(ApiError::Conflict(format!("a connector named {name} exists")));
        }
        connectors::save(&tx, &k).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(&tx, actor.who(), "connector.set", &name, &json!({"kind": k.kind}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn delete_connector(State(st): S, actor: Actor, Path(name): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if !connectors::delete(c, &name)? {
            return Err(ApiError::NotFound(format!("connector {name}")));
        }
        audit::record(c, actor.who(), "connector.delete", &name, &json!({}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ---- remote hosts (remote hosts design 2026-11-19) -----------------------------------------------

use super::hosts::{self, Host};

/// A host for the API: everyone sees its labels and health; admins also its address, keys and the
/// probe's error (ssh's last line, which usually names the address).
fn host_json(h: &Host, board: &hosts::Board, full: bool) -> serde_json::Value {
    let health = board.health(&h.name);
    let status = match (h.pending(), health.ok) {
        (true, _) => "pending",
        (false, None) => "unknown",
        (false, Some(true)) => "ok",
        (false, Some(false)) => "down",
    };
    let mut v = json!({
        "name": h.name, "labels": h.labels, "paused": h.paused, "max_runs": h.max_runs,
        "status": status, "checked_ms": health.checked_ms, "last_ok_ms": health.last_ok_ms,
        "in_use": board.in_use(&h.name),
    });
    if full {
        v["error"] = json!(health.error);
        v["target"] = json!(h.target);
        v["port"] = json!(h.port);
        v["host_keys"] = json!(h.host_keys);
        v["public_key"] = json!(h.public_key);
    }
    v
}

/// `<type> <key>` from a pasted line: `ssh-keyscan` puts the host first, a `.pub` file a comment last.
fn host_key_line(line: &str) -> String {
    let parts: Vec<&str> = line.split_whitespace().collect();
    let is_type = |p: &&str| p.starts_with("ssh-") || p.starts_with("ecdsa-");
    match parts.iter().position(is_type) {
        Some(i) if i + 1 < parts.len() => format!("{} {}", parts[i], parts[i + 1]),
        _ => line.trim().to_owned(),
    }
}

/// The host labels a queued run of `agent` (for `task`) still waits for (none, or not tied to
/// hosts: empty); a label the task is bound to waits for that host.
fn waiting_for_hosts(
    c: &Connection,
    board: &hosts::Board,
    agent: &str,
    task: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    let labels = agents::doc_of(c, agent)?.map(|d| d.front.hosts).unwrap_or_default();
    if labels.is_empty() {
        return Ok(Vec::new());
    }
    let bound = task.map(|t| hosts::bound(c, t)).transpose()?.unwrap_or_default();
    Ok(board.missing(&hosts::list(c)?, &labels, &bound))
}

/// A remote runner calling with its token (`authorization: Runner ghq_rk_…`, set by the front).
pub struct RunnerCaller {
    pub name: String,
}

fn runner_credential(parts: &Parts) -> Option<String> {
    parts
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Runner "))
        .map(str::to_owned)
}

impl FromRequestParts<Arc<WorkerState>> for RunnerCaller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &Arc<WorkerState>) -> Result<Self, Self::Rejection> {
        let token = runner_credential(parts).ok_or(ApiError::Unauthorized)?;
        let name = db(st, move |c| Ok(runners::by_token(c, &token)?)).await?;
        Ok(RunnerCaller {
            name: name.ok_or(ApiError::Unauthorized)?,
        })
    }
}

/// The root helper in a runner's VM, calling with its own token (`Runner ghq_rr_…`). The runner's
/// token is not valid here: `admin` can read that one.
pub struct RootCaller {
    pub name: String,
    token: String,
}

impl FromRequestParts<Arc<WorkerState>> for RootCaller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &Arc<WorkerState>) -> Result<Self, Self::Rejection> {
        let token = runner_credential(parts).ok_or(ApiError::Unauthorized)?;
        let t = token.clone();
        let name = db(st, move |c| Ok(runners::by_root_token(c, &t)?)).await?;
        Ok(RootCaller {
            name: name.ok_or(ApiError::Unauthorized)?,
            token,
        })
    }
}

fn runner_json(r: &runners::Runner) -> serde_json::Value {
    let mut v = serde_json::to_value(r).unwrap_or_default();
    v["online"] = json!(r.online(now_ms()));
    v
}

async fn list_runners(State(st): S, actor: Actor) -> ApiResult<Json<Vec<serde_json::Value>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        Ok(Json(runners::list(c)?.iter().map(runner_json).collect()))
    })
    .await
}

async fn create_runner(
    State(st): S,
    actor: Actor,
    Json(b): Json<serde_json::Value>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    // `flatten` and `deny_unknown_fields` do not mix: split the name off by hand.
    let mut b = b;
    let name = b
        .as_object_mut()
        .and_then(|o| o.remove("name"))
        .and_then(|n| n.as_str().map(str::to_owned))
        .ok_or_else(|| bad("name is required"))?;
    let settings: runners::Settings = serde_json::from_value(b).map_err(|e| bad(e.to_string()))?;
    let slug = st.company.clone();
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        runners::validate(&name, &settings).map_err(|e| bad(format!("{e:#}")))?;
        let tx = c.transaction()?;
        if runners::get(&tx, &name)?.is_some() {
            return Err(ApiError::Conflict(format!("a runner named {name} exists")));
        }
        let code = runners::create(&tx, &name, &settings, &slug)?;
        audit::record(
            &tx,
            actor.who(),
            "runner.create",
            &name,
            &json!({"labels": settings.labels, "max_runs": settings.max_runs, "sudo": settings.sudo}),
        )?;
        tx.commit()?;
        Ok((StatusCode::CREATED, Json(json!({"code": code}))))
    })
    .await
}

/// A change to a runner: the fields left out stay as they are.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunnerPatch {
    labels: Option<Vec<String>>,
    max_runs: Option<u32>,
    paused: Option<bool>,
    sudo: Option<bool>,
}

async fn patch_runner(
    State(st): S,
    actor: Actor,
    Path(name): Path<String>,
    Json(p): Json<RunnerPatch>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        let old = runners::get(&tx, &name)?.ok_or_else(|| ApiError::NotFound(format!("runner {name}")))?;
        let s = runners::Settings {
            labels: p.labels.unwrap_or(old.labels),
            max_runs: p.max_runs.unwrap_or(old.max_runs),
            paused: p.paused.unwrap_or(old.paused),
            sudo: p.sudo.unwrap_or(old.sudo),
        };
        runners::validate(&name, &s).map_err(|e| bad(format!("{e:#}")))?;
        runners::set(&tx, &name, &s)?;
        audit::record(
            &tx,
            actor.who(),
            "runner.set",
            &name,
            &json!({"labels": s.labels, "max_runs": s.max_runs, "paused": s.paused, "sudo": s.sudo}),
        )?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn runner_code(State(st): S, actor: Actor, Path(name): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    let slug = st.company.clone();
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        if runners::get(&tx, &name)?.is_none() {
            return Err(ApiError::NotFound(format!("runner {name}")));
        }
        let code = runners::new_code(&tx, &name, &slug)?;
        audit::record(&tx, actor.who(), "runner.code", &name, &json!({}))?;
        tx.commit()?;
        Ok(Json(json!({"code": code})))
    })
    .await
}

async fn delete_runner(State(st): S, actor: Actor, Path(name): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        if !runners::delete(&tx, &name, actor.who())? {
            return Err(ApiError::NotFound(format!("runner {name}")));
        }
        audit::record(&tx, actor.who(), "runner.delete", &name, &json!({}))?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    st.sched.poke();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct PairBody {
    password: String,
    /// The VM was set up anew: what tasks had in the old one is gone.
    #[serde(default)]
    fresh_vm: bool,
}

/// The Mac client trades the pairing code (as the credential) and the VM's password for the
/// runner's token and its root helper's.
async fn runner_pair(State(st): S, parts: Parts, Json(b): Json<PairBody>) -> ApiResult<Json<serde_json::Value>> {
    let code = runner_credential(&parts).ok_or(ApiError::Unauthorized)?;
    if b.password.is_empty() {
        return Err(bad("the VM's password is required"));
    }
    let vault = st
        .sched
        .vault()
        .cloned()
        .ok_or_else(|| bad("runners need the secrets vault"))?;
    let slug = st.company.clone();
    let out = db(&st, move |c| {
        let tx = c.transaction()?;
        let Some(p) = runners::pair(&tx, &vault, &code, &b.password, &slug, now_ms())? else {
            return Err(ApiError::Unauthorized);
        };
        if b.fresh_vm {
            runners::unbind_tasks(&tx, &p.name)?;
        }
        audit::record(&tx, audit::Who::SYSTEM, "runner.pair", &p.name, &json!({}))?;
        tx.commit()?;
        Ok(Json(
            json!({"name": p.name, "token": p.token, "root_token": p.root_token}),
        ))
    })
    .await;
    st.sched.poke();
    out
}

/// The CLI version `hyperhq mac upgrade` has to install (`null`: the server pins none).
async fn runner_cli(State(st): S, _runner: RunnerCaller) -> Json<serde_json::Value> {
    Json(json!({"version": st.sched.cli_version()}))
}

/// The longest a poll waits for work; the runner's heartbeat is at least this frequent.
const POLL_WAIT_MAX_MS: u64 = 30_000;
const POLL_STATE_MAX: usize = 64 * 1024;

/// Every poll is the runner's heartbeat and carries its state. It answers with new jobs and
/// control messages, waiting up to `wait_ms` (≤ 30 s) for some to arrive.
async fn runner_poll(
    State(st): S,
    runner: RunnerCaller,
    Json(state): Json<serde_json::Value>,
) -> ApiResult<Json<serde_json::Value>> {
    // Every member can read the state (`GET /runners`): a runner gets no room to park data there.
    if state.to_string().len() > POLL_STATE_MAX {
        return Err(bad("the runner's state is limited to 64 KiB"));
    }
    let wait = state["wait_ms"].as_u64().unwrap_or(0).min(POLL_WAIT_MAX_MS);
    // The runs the runner is running, when it says (absent: it does not know yet, e.g. a test).
    let runs: Option<Vec<String>> = state.get("runs").and_then(|r| serde_json::from_value(r.clone()).ok());
    let name = runner.name.clone();
    db(&st, move |c| {
        runners::record_poll(c, &name, &state, now_ms())?;
        Ok(())
    })
    .await?;
    if let Some(runs) = runs {
        st.sched.runners.reported(&runner.name, &runs);
    }
    st.sched.poke();
    let (jobs, control) = st
        .sched
        .runners
        .take(&runner.name, std::time::Duration::from_millis(wait))
        .await;
    Ok(Json(json!({"jobs": jobs, "control": control})))
}

#[derive(Deserialize)]
struct RootPoll {
    running: Option<String>,
    #[serde(default)]
    wait_ms: u64,
    /// The helper process and its count of polls; an older helper sends neither.
    helper: Option<String>,
    #[serde(default)]
    seq: u64,
}

/// The root helper's heartbeat. It answers with a command to run, or with `cancel` for the one
/// that runs, waiting up to `wait_ms` (≤ 30 s) for either.
async fn root_poll(State(st): S, root: RootCaller, Json(b): Json<RootPoll>) -> ApiResult<Json<serde_json::Value>> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(b.wait_ms.min(POLL_WAIT_MAX_MS));
    let (name, running) = (root.name.clone(), b.running.clone());
    // Whether no newer poll of the helper has arrived: one that is late or still waits must
    // neither give up nor take a command.
    let (board, of, helper, seq) = (st.sched.runners.clone(), root.name.clone(), b.helper.clone(), b.seq);
    let newest = move || helper.as_ref().is_none_or(|h| board.root_poll(&of, h, seq));
    let nothing = || Ok(Json(json!({"command": null, "cancel": false})));
    if !newest() {
        return nothing();
    }
    // Only at the start: what another poll takes while this one waits is not lost.
    let lost = db(&st, move |c| {
        runners::record_root_poll(c, &name, now_ms())?;
        Ok(super::sudo::lose(c, &name, running.as_deref())?)
    })
    .await?;
    if lost {
        st.sched.sudo_wake.notify_waiters();
    }
    loop {
        let woken = st.sched.sudo_wake.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        let (name, token, running) = (root.name.clone(), root.token.clone(), b.running.clone());
        let (board, still) = (st.sched.runners.clone(), newest.clone());
        let (command, cancel) = db(&st, move |c| {
            // The runner may have been paired again or removed while this waited.
            if runners::by_root_token(c, &token)?.as_deref() != Some(name.as_str()) {
                return Err(ApiError::Unauthorized);
            }
            // Asked here, where no other poll can take or give up in between.
            if !still() {
                return Ok((None, false));
            }
            Ok(match &running {
                Some(id) => (None, super::sudo::cancelled(c, &board, &name, id)?),
                None => (super::sudo::take(c, &board, &name)?, false),
            })
        })
        .await?;
        let now = tokio::time::Instant::now();
        if command.is_some() || cancel || now >= deadline {
            return Ok(Json(json!({"command": command, "cancel": cancel})));
        }
        // A stop or a command that became ready does not wake this, so it looks again every second.
        let next = deadline.min(now + std::time::Duration::from_secs(1));
        let _ = tokio::time::timeout_at(next, woken).await;
    }
}

/// The helper reports how a command ended.
async fn root_result(
    State(st): S,
    root: RootCaller,
    Path(id): Path<String>,
    Json(b): Json<super::sudo::Report>,
) -> ApiResult<StatusCode> {
    let cmd = id.clone();
    if !db(&st, move |c| Ok(super::sudo::finish(c, &root.name, &cmd, &b)?)).await? {
        return Err(ApiError::NotFound(format!("command {id}")));
    }
    st.sched.sudo_wake.notify_waiters();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct OffsetQuery {
    #[serde(default)]
    offset: u64,
}

/// What the front lets through; axum takes only 2 MB by default, and the runner skips a file the
/// server refuses.
const RUNNER_BODY: usize = 16 << 20;

/// One part of a result file or a memory file of the caller's run, also after the run ended (a
/// runner that lost its connection uploads when it is back).
async fn runner_upload(
    State(st): S,
    runner: RunnerCaller,
    Path((run, kind, path)): Path<(String, String, String)>,
    Query(q): Query<OffsetQuery>,
    body: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    let rel = super::remote::safe_rel(&path).ok_or_else(|| bad("a plain relative path is required"))?;
    let name = runner.name.clone();
    let rid = run.clone();
    let owner: Option<(String, Option<String>)> = db(&st, move |c| {
        Ok(c.query_row(
            "SELECT agent_id, task_id FROM runs WHERE id=?1 AND runner=?2",
            params![rid, name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
    })
    .await?;
    let (agent, task) = owner.ok_or_else(|| ApiError::NotFound(format!("run {run}")))?;
    let base = match (kind.as_str(), task) {
        ("results", Some(t)) => st.sched.layout().task_dir(&t).join("results"),
        ("memory", _) => st.sched.agent_memory_dir(&agent),
        _ => return Err(ApiError::NotFound(format!("{kind} of run {run}"))),
    };
    let written = tokio::task::spawn_blocking(move || super::remote::write_part(&base, &rel, q.offset, &body))
        .await
        .map_err(anyhow::Error::from)??;
    match written {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(super::remote::PartError::Gap) => {
            Err(ApiError::Conflict("the part must start at the end of the file".into()))
        }
        Err(super::remote::PartError::NotPlain) => Err(bad("the path runs through a link or a file")),
    }
}

async fn runner_job(State(st): S, runner: RunnerCaller, Path(run): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    st.sched
        .runners
        .bundle(&runner.name, &run)
        .map(Json)
        .ok_or_else(|| ApiError::NotFound(format!("run {run}")))
}

async fn runner_events(
    State(st): S,
    runner: RunnerCaller,
    Path(run): Path<String>,
    body: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    if st.sched.runners.events(&runner.name, &run, &body).await {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound(format!("run {run}")))
    }
}

#[derive(Deserialize)]
struct ExitBody {
    code: Option<i32>,
    signal: Option<i32>,
    #[serde(default)]
    stderr: String,
    #[serde(default)]
    runner_stopped: bool,
}

async fn runner_exit(
    State(st): S,
    runner: RunnerCaller,
    Path(run): Path<String>,
    Json(b): Json<ExitBody>,
) -> ApiResult<StatusCode> {
    let exit = crate::run::supervisor::Exit {
        code: b.code,
        signal: b.signal,
        runner_stopped: b.runner_stopped,
    };
    if st.sched.runners.exit(&runner.name, &run, exit, &b.stderr).await {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound(format!("run {run}")))
    }
}

/// The runner label a queued run of `agent` waits for (`run_on`).
fn waiting_for_runner(c: &Connection, agent: &str) -> anyhow::Result<Option<String>> {
    Ok(agents::doc_of(c, agent)?.and_then(|d| d.front.run_on))
}

async fn list_hosts(State(st): S, actor: Actor) -> ApiResult<Json<Vec<serde_json::Value>>> {
    let sched = st.sched.clone();
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let full = actor.can(Permission::ManageCompany, None);
        Ok(Json(
            hosts::list(c)?
                .iter()
                .map(|h| host_json(h, sched.hosts_board(), full))
                .collect(),
        ))
    })
    .await
}

async fn put_host(
    State(st): S,
    actor: Actor,
    Path(name): Path<String>,
    Query(q): Query<CreateQuery>,
    Json(mut h): Json<Host>,
) -> ApiResult<StatusCode> {
    let saved = db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if h.name != name {
            return Err(bad("the name in the body must match the path"));
        }
        h.host_keys = h.host_keys.iter().map(|k| host_key_line(k)).collect();
        let tx = c.transaction()?;
        let old = hosts::get(&tx, &name)?;
        if q.create && old.is_some() {
            return Err(ApiError::Conflict(format!("a host named {name} exists")));
        }
        // The public key belongs to the key made on the server; the body cannot change it.
        h.public_key = old.and_then(|o| o.public_key);
        hosts::save(&tx, &h).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(
            &tx,
            actor.who(),
            "host.set",
            &name,
            &json!({"labels": h.labels, "paused": h.paused, "max_runs": h.max_runs}),
        )?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await?;
    st.sched.hosts_changed.notify_one();
    Ok(saved)
}

async fn delete_host(State(st): S, actor: Actor, Path(name): Path<String>) -> ApiResult<StatusCode> {
    let n = name.clone();
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        if !hosts::delete(&tx, &n, actor.who())? {
            return Err(ApiError::NotFound(format!("host {n}")));
        }
        audit::record(&tx, actor.who(), "host.delete", &n, &json!({}))?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    st.sched.hosts_board().forget(&name);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct HostKeyBody {
    #[serde(default)]
    labels: Vec<String>,
}

/// "Add Mac": a fresh key pair made here (the private half straight into the vault, never
/// returned), on a new pending host or an existing one (which then needs the setup script again).
async fn host_key(
    State(st): S,
    actor: Actor,
    Path(name): Path<String>,
    Query(q): Query<CreateQuery>,
    Json(b): Json<HostKeyBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let a = actor.clone();
    db(&st, move |c| check(c, &a, Permission::ManageCompany, None)).await?;
    if !hosts::valid_label(&name) {
        return Err(bad("host names use a-z, 0-9 and -, up to 32 characters"));
    }
    let tmp = st.sched.run_private_dir(&format!("keygen-{}", crate::db::new_id()));
    let (private, public) = hosts::generate_key(std::path::Path::new("ssh-keygen"), &tmp, &format!("hyperhq-{name}"))
        .await
        .map_err(ApiError::Internal)?;
    let vault = st.sched.vault().cloned().ok_or_else(|| bad("no secrets vault"))?;
    let public2 = public.clone();
    // Read and write in one transaction: a host saved while the key was made is not overwritten.
    db(&st, move |c| {
        let tx = c.transaction()?;
        let old = hosts::get(&tx, &name)?;
        if q.create && old.is_some() {
            return Err(ApiError::Conflict(format!("a host named {name} exists")));
        }
        // A new key: the Mac knows only the old one until the script runs again, so wait for it.
        let h = match old {
            Some(h) => Host {
                host_keys: Vec::new(),
                public_key: Some(public2),
                ..h
            },
            None => Host {
                name: name.clone(),
                target: None,
                port: 22,
                public_key: Some(public2),
                host_keys: Vec::new(),
                labels: b.labels,
                max_runs: 1,
                paused: false,
            },
        };
        hosts::save(&tx, &h).map_err(|e| bad(format!("{e:#}")))?;
        vault.put(&tx, &hosts::key_secret(&name), &private, actor.who())?;
        audit::record(&tx, actor.who(), "host.key", &name, &json!({}))?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    st.sched.hosts_changed.notify_one();
    Ok(Json(json!({"public_key": public})))
}

// ---- grants (org model spec §7) ------------------------------------------------------------------

use super::grants::{self, Grant};

/// Everyone sees who was granted what (names only).
async fn list_grants(State(st): S, actor: Actor) -> ApiResult<Json<Vec<Grant>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        Ok(Json(grants::list(c)?))
    })
    .await
}

/// `{scope}/{scope_id}/{kind}/{name}`.
type GrantPath = Path<(String, String, String, String)>;

async fn put_grant(
    State(st): S,
    actor: Actor,
    Path((scope, scope_id, kind, name)): GrantPath,
) -> ApiResult<StatusCode> {
    let g = Grant {
        scope,
        scope_id,
        kind,
        name,
    };
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        grants::add(&tx, &g).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(&tx, actor.who(), "grant.add", &g.name, &json!(g))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn delete_grant(
    State(st): S,
    actor: Actor,
    Path((scope, scope_id, kind, name)): GrantPath,
) -> ApiResult<StatusCode> {
    let g = Grant {
        scope,
        scope_id,
        kind,
        name,
    };
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        if !grants::remove(&tx, &g)? {
            return Err(ApiError::NotFound(format!("grant of {}", g.name)));
        }
        audit::record(&tx, actor.who(), "grant.remove", &g.name, &json!(g))?;
        // Left on the list, the removed secret would raise a notice on every run.
        if g.scope == "agent" && g.kind == "secret" {
            agents::unlist_secret(&tx, &g.scope_id, &g.name, actor.who())?;
        }
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ---- files people attach to a task --------------------------------------------------------------

use super::files;

/// The task, if `actor` may change what is attached to it.
async fn writable_task(st: &WorkerState, actor: &Actor, id: String) -> ApiResult<store::Task> {
    let actor = actor.clone();
    db(st, move |c| {
        let task = task_or_404(c, &id)?;
        check(c, &actor, Permission::WriteTasks, task.project_id.as_deref())?;
        Ok(task)
    })
    .await
}

async fn list_task_files(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<Vec<artifacts::Entry>>> {
    let task = db(&st, move |c| seen_task(c, &actor, &id)).await?;
    let root = files::dir(&st.sched.layout(), &task.id);
    Ok(Json(
        tokio::task::spawn_blocking(move || artifacts::list(&root))
            .await
            .map_err(anyhow::Error::from)?,
    ))
}

async fn get_task_file(State(st): S, actor: Actor, Path((id, name)): Path<(String, String)>) -> ApiResult<Response> {
    let task = db(&st, move |c| seen_task(c, &actor, &id)).await?;
    serve_file(files::dir(&st.sched.layout(), &task.id), name).await
}

async fn put_task_file(
    State(st): S,
    actor: Actor,
    Path((id, name)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    let task = writable_task(&st, &actor, id).await?;
    let (layout, tid, n, bytes) = (st.sched.layout(), task.id.clone(), name.clone(), body.len());
    tokio::task::spawn_blocking(move || files::add(&layout, &tid, &n, &body))
        .await
        .map_err(anyhow::Error::from)?
        .map_err(|e| match e {
            files::AddError::Name => bad(
                "a file name is up to 200 bytes, without slashes or control characters, and does not start with a dot",
            ),
            files::AddError::TooLarge => bad("a file may have at most 16 MiB"),
            files::AddError::Exists => ApiError::Conflict("the task has a file of that name".into()),
            files::AddError::Full => ApiError::Conflict("a task takes at most 50 files and 32 MiB".into()),
            files::AddError::Io(e) => ApiError::Internal(e.into()),
        })?;
    db(&st, move |c| {
        audit::record(
            c,
            actor.who(),
            "task.file_add",
            &task.id,
            &json!({"name": name, "bytes": bytes}),
        )?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn delete_task_file(
    State(st): S,
    actor: Actor,
    Path((id, name)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let task = writable_task(&st, &actor, id).await?;
    let (layout, tid, n) = (st.sched.layout(), task.id.clone(), name.clone());
    let removed = tokio::task::spawn_blocking(move || files::remove(&layout, &tid, &n))
        .await
        .map_err(anyhow::Error::from)?
        .map_err(anyhow::Error::from)?;
    if !removed {
        return Err(ApiError::NotFound(format!("file {name} on task {}", task.id)));
    }
    db(&st, move |c| {
        audit::record(c, actor.who(), "task.file_remove", &task.id, &json!({"name": name}))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ---- artifacts (spec §12) ----------------------------------------------------------------------

use super::artifacts;

async fn task_results_dir(st: &WorkerState, actor: Actor, id: String) -> ApiResult<std::path::PathBuf> {
    let task = db(st, move |c| seen_task(c, &actor, &id)).await?;
    Ok(artifacts::results_dir(&st.sched.layout(), &task))
}

async fn list_artifacts(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<Vec<artifacts::Entry>>> {
    let root = task_results_dir(&st, actor, id).await?;
    Ok(Json(
        tokio::task::spawn_blocking(move || artifacts::list(&root))
            .await
            .map_err(anyhow::Error::from)?,
    ))
}

/// One result file. Previews (text, images, PDF) are inline; anything else is a download. Served
/// under a sandbox policy, so even a file a browser misreads cannot run in the app's origin.
async fn get_artifact(State(st): S, actor: Actor, Path((id, path)): Path<(String, String)>) -> ApiResult<Response> {
    let root = task_results_dir(&st, actor, id).await?;
    serve_file(root, path).await
}

/// One file below `root`, opened without following links.
async fn serve_file(root: std::path::PathBuf, path: String) -> ApiResult<Response> {
    let p = path.clone();
    let read = tokio::task::spawn_blocking(move || -> std::io::Result<Option<Vec<u8>>> {
        use std::io::Read;
        let (f, len) = artifacts::open(&root, &p)?;
        if len > artifacts::MAX_FILE {
            return Ok(None);
        }
        let mut data = Vec::with_capacity(len as usize);
        f.take(artifacts::MAX_FILE).read_to_end(&mut data)?;
        Ok(Some(data))
    })
    .await
    .map_err(anyhow::Error::from)?;
    let data = match read {
        Ok(Some(d)) => d,
        Ok(None) => return Err(bad("this file is larger than 64 MiB; fetch it from the server")),
        Err(_) => return Err(ApiError::NotFound(format!("file {path}"))),
    };
    let name = path.rsplit('/').next().unwrap_or("file");
    let (ct, inline) = artifacts::content_type(name);
    let safe_name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".-_".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    // The real name for browsers that read it (RFC 6266), the ASCII one above for the rest.
    let encoded: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b".-_".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let disposition = format!(
        "{}; filename=\"{safe_name}\"; filename*=UTF-8''{encoded}",
        if inline { "inline" } else { "attachment" }
    );
    // Chrome's PDF viewer does not run in a sandboxed document; PDFs get no sandbox but cannot script the app.
    let csp = if ct == "application/pdf" {
        "default-src 'none'; object-src 'self'"
    } else {
        "sandbox; default-src 'none'; img-src 'self'; style-src 'unsafe-inline'"
    };
    Ok((
        [
            ("content-type", ct.to_owned()),
            ("content-disposition", disposition),
            ("content-security-policy", csp.to_owned()),
            ("x-content-type-options", "nosniff".to_owned()),
        ],
        data,
    )
        .into_response())
}

// ---- live chat (spec §6.8) ---------------------------------------------------------------------

use super::chat::{self, ChatError};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewChat {
    agent_id: String,
}

async fn create_chat(State(st): S, actor: Actor, Json(b): Json<NewChat>) -> ApiResult<(StatusCode, Json<chat::Chat>)> {
    db(&st, move |c| {
        check(c, &actor, Permission::WriteTasks, None)?;
        may_use_agent(c, &actor, &b.agent_id)?;
        let chat = chat::create(c, &b.agent_id, &actor.id).map_err(|e| bad(format!("{e:#}")))?;
        Ok((StatusCode::CREATED, Json(chat)))
    })
    .await
}

/// The chat, for reading.
fn seen_chat(c: &Connection, actor: &Actor, id: &str) -> ApiResult<chat::Chat> {
    let chat = chat::get(c, id)?.ok_or_else(|| ApiError::NotFound(format!("chat {id}")))?;
    see(actor, &Object::Chat { by: &chat.created_by })?;
    Ok(chat)
}

/// The chat, for writing to it.
fn own_chat(c: &Connection, actor: &Actor, id: &str) -> ApiResult<chat::Chat> {
    check(c, actor, Permission::WriteTasks, None)?;
    seen_chat(c, actor, id)
}

async fn list_chats(State(st): S, actor: Actor) -> ApiResult<Json<Vec<chat::Chat>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut all = chat::list(c)?;
        all.retain(|ch| visible(&actor, &Object::Chat { by: &ch.created_by }));
        Ok(Json(all))
    })
    .await
}

async fn get_chat(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    let i = id.clone();
    let (c, msgs, steps) = db(&st, move |c| {
        let chat = seen_chat(c, &actor, &i)?;
        Ok((chat, chat::messages(c, &i)?, chat::steps(c, &i)?))
    })
    .await?;
    let live = st.sched.chat_is_live(&id).await;
    Ok(Json(
        json!({ "chat": c, "messages": msgs, "steps": steps, "live": live }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatMessage {
    body: String,
}

async fn post_chat_message(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(b): Json<ChatMessage>,
) -> ApiResult<StatusCode> {
    if b.body.trim().is_empty() {
        return Err(bad("body is required"));
    }
    let (a, i) = (actor.clone(), id.clone());
    db(&st, move |c| own_chat(c, &a, &i)).await?;
    match st.sched.chat_send(&id, &actor.id, &b.body).await {
        Ok(()) => Ok(StatusCode::ACCEPTED),
        Err(ChatError::Busy) => Err(bad("all chat slots are busy; try again in a moment")),
        Err(ChatError::Refused(why)) => Err(ApiError::BadRequest(why)),
        Err(ChatError::NotFound) => Err(ApiError::NotFound(format!("chat {id}"))),
        Err(ChatError::Other(e)) => Err(ApiError::Internal(e)),
    }
}

async fn close_chat(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let i = id.clone();
    db(&st, move |c| own_chat(c, &actor, &i)).await?;
    st.sched.chat_close(&id).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Turns a chat into a task for its agent (spec §6.8).
async fn chat_task(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<(StatusCode, Json<store::Task>)> {
    // Check, create and link are separate steps; one turn at a time, so two clicks make one task.
    static TURNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turning = TURNING.lock().await;
    let (i, a) = (id.clone(), actor.clone());
    let fields = db(&st, move |c| {
        let chat = own_chat(c, &a, &i)?;
        if chat.task_id.is_some() {
            return Err(ApiError::Conflict("this chat is already a task".into()));
        }
        Ok(chat::to_task_fields(&chat, &chat::messages(c, &i)?))
    })
    .await?;
    let task = create_task_as(&st, actor, fields).await?;
    let (tid, cid) = (task.id.clone(), id);
    db(&st, move |c| {
        c.execute("UPDATE chats SET task_id=?2 WHERE id=?1", params![cid, tid])?;
        Ok(())
    })
    .await?;
    Ok((StatusCode::CREATED, Json(task)))
}

// ---- notes (org model spec §9) -----------------------------------------------------------------

use super::notes::{self, Note, Share};

/// The note, for reading. A hidden note and a missing one answer alike.
fn seen_note(c: &Connection, actor: &Actor, id: &str) -> ApiResult<Note> {
    let note = notes::load(c, &actor.id, Some(id))?
        .pop()
        .ok_or_else(|| ApiError::NotFound("not found".into()))?;
    see(actor, &Object::note(&note))?;
    Ok(note)
}

/// The note, for changing it: only its author does, also when it is shared.
fn own_note(c: &Connection, actor: &Actor, id: &str) -> ApiResult<Note> {
    let note = seen_note(c, actor, id)?;
    if note.author_id != actor.id {
        return Err(ApiError::Forbidden);
    }
    Ok(note)
}

async fn list_notes(State(st): S, actor: Actor) -> ApiResult<Json<Vec<Note>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut all = notes::load(c, &actor.id, None)?;
        all.retain(|n| visible(&actor, &Object::note(n)));
        Ok(Json(all))
    })
    .await
}

async fn get_note(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<Note>> {
    db(&st, move |c| seen_note(c, &actor, &id).map(Json)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteFields {
    body: Option<String>,
    shares: Option<Vec<Share>>,
}

async fn create_note(State(st): S, actor: Actor, Json(f): Json<NoteFields>) -> ApiResult<(StatusCode, Json<Note>)> {
    db(&st, move |c| {
        // Whoever could not read their own note writes none: people of the company only.
        see(
            &actor,
            &Object::Note {
                by: &actor.id,
                shared: false,
            },
        )?;
        let tx = c.transaction()?;
        let id = notes::create(&tx, &actor.id, f.body.as_deref().unwrap_or_default())?;
        save_note(&tx, &actor, &id, &f, "note.create")?;
        tx.commit()?;
        Ok((StatusCode::CREATED, Json(seen_note(c, &actor, &id)?)))
    })
    .await
}

/// Writes the given fields. The audit entry names the note only: admins read the log.
fn save_note(c: &Connection, actor: &Actor, id: &str, f: &NoteFields, action: &str) -> ApiResult<()> {
    for s in f.shares.iter().flatten() {
        let known = match s.kind.as_str() {
            "department" => departments::get(c, &s.id)?.is_some(),
            "project" => domain::get_project(c, &s.id)?.is_some(),
            "user" => s.id != actor.id && authz::member_role(c, &s.id)?.is_some(),
            _ => false,
        };
        if !known {
            return Err(bad("share with a department, a project or another member"));
        }
    }
    notes::update(c, id, f.body.as_deref(), f.shares.as_deref())?;
    audit::record(c, actor.who(), action, id, &json!({}))?;
    Ok(())
}

async fn update_note(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(f): Json<NoteFields>,
) -> ApiResult<Json<Note>> {
    db(&st, move |c| {
        own_note(c, &actor, &id)?;
        let tx = c.transaction()?;
        save_note(&tx, &actor, &id, &f, "note.update")?;
        tx.commit()?;
        seen_note(c, &actor, &id).map(Json)
    })
    .await
}

async fn delete_note(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        own_note(c, &actor, &id)?;
        let tx = c.transaction()?;
        notes::delete(&tx, &id)?;
        audit::record(&tx, actor.who(), "note.delete", &id, &json!({}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteTask {
    department_id: Option<String>,
    project_id: Option<String>,
}

/// Turns a note into a task: from here on its text is the task's, for everyone who sees the task.
async fn note_task(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(t): Json<NoteTask>,
) -> ApiResult<(StatusCode, Json<store::Task>)> {
    // As for chats: one turn at a time, so two clicks make one task.
    static TURNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turning = TURNING.lock().await;
    let (i, a) = (id.clone(), actor.clone());
    let note = db(&st, move |c| own_note(c, &a, &i)).await?;
    if note.task_id.is_some() {
        return Err(ApiError::Conflict("this note is already a task".into()));
    }
    let fields = NewTask {
        title: notes::title(&note.body).ok_or_else(|| bad("the note is empty"))?,
        description: note.body,
        department_id: t.department_id,
        project_id: t.project_id,
        ..Default::default()
    };
    let task = create_task_as(&st, actor, fields).await?;
    let tid = task.id.clone();
    db(&st, move |c| Ok(notes::link_task(c, &id, &tid)?)).await?;
    Ok((StatusCode::CREATED, Json(task)))
}

// ---- routines (spec §6.6) ----------------------------------------------------------------------

use super::routines::{self, Fired, RoutineFields};

async fn list_routines(State(st): S, actor: Actor) -> ApiResult<Json<Vec<routines::Routine>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut all = routines::list(c)?;
        all.retain(|r| visible(&actor, &Object::Department(&r.department_id)));
        Ok(Json(all))
    })
    .await
}

async fn create_routine(
    State(st): S,
    actor: Actor,
    Json(mut f): Json<RoutineFields>,
) -> ApiResult<(StatusCode, Json<routines::Routine>)> {
    db(&st, move |c| {
        let department = match f.department_id.take() {
            Some(d) => d,
            None => departments::default_for(c, None, actor.who())?,
        };
        check_leads(c, &actor, &department)?;
        check_routine_refs(c, &actor, &f)?;
        f.department_id = Some(department);
        let tx = c.transaction()?;
        let r = routines::save(&tx, None, &f).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(
            &tx,
            actor.who(),
            "routine.create",
            &r.id,
            &json!({"name": r.name, "cron": r.cron}),
        )?;
        tx.commit()?;
        Ok((StatusCode::CREATED, Json(r)))
    })
    .await
}

async fn update_routine(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(f): Json<RoutineFields>,
) -> ApiResult<Json<routines::Routine>> {
    db(&st, move |c| {
        check_routine(c, &actor, &id)?;
        // Moving a routine needs the same right in the department it goes to.
        if let Some(d) = &f.department_id {
            check_leads(c, &actor, d)?;
        }
        check_routine_refs(c, &actor, &f)?;
        let tx = c.transaction()?;
        let r = routines::save(&tx, Some(&id), &f).map_err(|e| bad(format!("{e:#}")))?;
        audit::record(
            &tx,
            actor.who(),
            "routine.update",
            &id,
            &json!({"cron": f.cron, "enabled": f.enabled, "overlap": f.overlap, "pass_body": f.pass_body}),
        )?;
        tx.commit()?;
        Ok(Json(r))
    })
    .await
}

/// A routine creates tasks without a person at hand, so whoever sets its project and agent needs
/// the rights to create that task themselves.
fn check_routine_refs(c: &Connection, actor: &Actor, f: &RoutineFields) -> ApiResult<()> {
    if let Some(p) = f.project_id.as_deref().filter(|p| !p.is_empty()) {
        check(c, actor, Permission::WriteTasks, Some(p))?;
    }
    if let Some(a) = f.assignee_agent_id.as_deref().filter(|a| !a.is_empty())
        && store::get_agent(c, a)?.is_some()
    {
        may_use_agent(c, actor, a)?;
    }
    Ok(())
}

/// Routines belong to a department: its lead and the admins manage them.
fn check_routine(c: &Connection, actor: &Actor, id: &str) -> ApiResult<()> {
    let r = routines::get(c, id)?.ok_or_else(|| ApiError::NotFound(format!("routine {id}")))?;
    check_leads(c, actor, &r.department_id)
}

async fn delete_routine(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check_routine(c, &actor, &id)?;
        let tx = c.transaction()?;
        // Tasks keep existing; they only lose the link to the routine.
        tx.execute("UPDATE tasks SET routine_id=NULL WHERE routine_id=?1", [&id])?;
        if tx.execute("DELETE FROM routines WHERE id=?1", [&id])? == 0 {
            return Err(ApiError::NotFound(format!("routine {id}")));
        }
        audit::record(&tx, actor.who(), "routine.delete", &id, &json!({}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

const WEBHOOK_MIN_INTERVAL_MS: i64 = 60_000;

async fn fire_and_wake(
    st: &WorkerState,
    id: String,
    how: &'static str,
    actor: Option<Actor>,
    data: Option<String>,
) -> ApiResult<serde_json::Value> {
    let fired = db(st, move |c| {
        let r = routines::get(c, &id)?.ok_or_else(|| ApiError::NotFound(format!("routine {id}")))?;
        if let Some(a) = &actor {
            check(c, a, Permission::WriteTasks, r.project_id.as_deref())?;
        }
        // "run now" by a person works on a disabled routine too (trying it before switching it on);
        // a webhook never fires one.
        if !r.enabled && how != "manual" {
            return Err(bad("this routine is disabled"));
        }
        // A leaked token or a sender stuck in a retry loop cannot create a flood of tasks.
        let wait_ms = r.last_fired_ms.map_or(0, |t| t + WEBHOOK_MIN_INTERVAL_MS - now_ms());
        if how == "webhook" && wait_ms > 0 {
            let secs = (wait_ms as u64).div_ceil(1000);
            return Err(ApiError::TooManyRequests("fired less than a minute ago".into(), secs));
        }
        if let Some(p) = &r.project_id
            && domain::is_archived(c, p)?
        {
            return Err(bad(ARCHIVED));
        }
        let tx = c.transaction()?;
        let f = routines::fire(&tx, &r, how, data.as_deref())?;
        tx.commit()?;
        Ok(f)
    })
    .await?;
    Ok(match fired {
        Fired::Created { task_id, wake } => {
            if let Some(agent) = wake {
                st.sched.enqueue(&agent, &task_id, "routine").await?;
            }
            json!({"task_id": task_id})
        }
        Fired::Skipped { open_task } => json!({"skipped": true, "open_task": open_task}),
    })
}

async fn fire_routine(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    fire_and_wake(&st, id, "manual", Some(actor), None).await.map(Json)
}

/// Turns the webhook on and returns its token once; calling again replaces the token.
async fn enable_webhook(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<serde_json::Value>> {
    let (token, hash) = crate::auth::new_token();
    let rid = id.clone();
    db(&st, move |c| {
        check_routine(c, &actor, &rid)?;
        let tx = c.transaction()?;
        if tx.execute("UPDATE routines SET webhook_hash=?2 WHERE id=?1", params![rid, hash])? == 0 {
            return Err(ApiError::NotFound(format!("routine {rid}")));
        }
        audit::record(&tx, actor.who(), "routine.webhook.enable", &rid, &json!({}))?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    let path = format!("/hooks/{id}");
    Ok(Json(
        json!({"url_path": path, "token": token, "header": "X-HyperHQ-Token"}),
    ))
}

async fn disable_webhook(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check_routine(c, &actor, &id)?;
        let tx = c.transaction()?;
        tx.execute("UPDATE routines SET webhook_hash=NULL WHERE id=?1", [&id])?;
        audit::record(&tx, actor.who(), "routine.webhook.disable", &id, &json!({}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

/// Reached only through the front's `/hooks/<id>`; the token proves the caller.
async fn webhook_fire(
    State(st): S,
    Path(id): Path<String>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> ApiResult<Json<serde_json::Value>> {
    let token = headers
        .get("x-hyperhq-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let (rid, hash) = (id.clone(), crate::auth::sha256_hex(&token));
    let pass_body = db(&st, move |c| {
        let stored: Option<(Option<String>, bool)> = c
            .query_row(
                "SELECT webhook_hash, pass_body FROM routines WHERE id=?1 AND enabled=1",
                [&rid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(match stored {
            Some((Some(h), pass)) if !token.is_empty() && h == hash => Some(pass),
            _ => None,
        })
    })
    .await?
    .ok_or(ApiError::Unauthorized)?;
    // Checked before firing, so a refused body does not use up the minute's slot.
    let data = if pass_body {
        if headers.contains_key("x-hyperhq-body-too-large") || body.len() > routines::WEBHOOK_BODY_MAX {
            return Err(ApiError::TooLarge("the body is over 16 KB".into()));
        }
        Some(String::from_utf8(body.to_vec()).map_err(|_| bad("the body is not UTF-8 text"))?)
    } else {
        None
    };
    fire_and_wake(&st, id, "webhook", None, data).await.map(Json)
}

// ---- usage and budgets (spec §13) ----------------------------------------------------------------

#[derive(Deserialize)]
struct UsageQuery {
    month: Option<String>,
}

async fn usage_report(State(st): S, actor: Actor, Query(q): Query<UsageQuery>) -> ApiResult<Json<serde_json::Value>> {
    let (y, m) = match q.month.as_deref() {
        Some(s) => super::usage::parse_month(s).ok_or_else(|| bad("month must be YYYY-MM"))?,
        None => super::usage::year_month(now_ms()),
    };
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        Ok(Json(super::usage::report(c, y, m)?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BudgetBody {
    monthly_tokens: i64,
}

/// `scope` is `company` (id `company`), `department` or `project` (with its id). Agent budgets live in AGENT.md.
async fn set_budget(
    State(st): S,
    actor: Actor,
    Path((scope, id)): Path<(String, String)>,
    Json(b): Json<BudgetBody>,
) -> ApiResult<StatusCode> {
    if b.monthly_tokens <= 0 {
        return Err(bad("monthly_tokens must be positive"));
    }
    db(&st, move |c| {
        match scope.as_str() {
            "company" if id == "company" => check(c, &actor, Permission::ManageCompany, None)?,
            "project" => {
                domain::get_project(c, &id)?.ok_or_else(|| ApiError::NotFound(format!("project {id}")))?;
                check(c, &actor, Permission::ManageCompany, None)?
            }
            "department" => {
                department_or_404(c, &id)?;
                check(c, &actor, Permission::ManageCompany, None)?
            }
            _ => {
                return Err(bad(
                    "scope is company/company, department/<id> or project/<id>; agent budgets are set in AGENT.md",
                ));
            }
        }
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO budgets(scope, scope_id, monthly_tokens) VALUES(?1, ?2, ?3)
             ON CONFLICT(scope, scope_id) DO UPDATE SET monthly_tokens=?3",
            params![scope, id, b.monthly_tokens],
        )?;
        audit::record(
            &tx,
            actor.who(),
            "budget.set",
            &format!("{scope}/{id}"),
            &json!({"monthly_tokens": b.monthly_tokens}),
        )?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await?;
    st.sched.poke();
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_budget(State(st): S, actor: Actor, Path((scope, id)): Path<(String, String)>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        let n = tx.execute("DELETE FROM budgets WHERE scope=?1 AND scope_id=?2", params![scope, id])?;
        if n == 0 {
            return Err(ApiError::NotFound(format!("budget {scope}/{id}")));
        }
        audit::record(&tx, actor.who(), "budget.delete", &format!("{scope}/{id}"), &json!({}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await?;
    st.sched.poke();
    Ok(StatusCode::NO_CONTENT)
}

// ---- approvals (spec §7: dangerous actions wait for a person) ------------------------------------

async fn list_approvals(State(st): S, actor: Actor) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut q = c.prepare(
            "SELECT a.id, a.task_id, a.agent_id, g.name, a.tool_name, a.input, a.status, a.reason, a.created_ms,
                    s.runner, s.run_as, s.reason, a.blocked_by
             FROM approvals a JOIN agents g ON g.id=a.agent_id LEFT JOIN sudo_commands s ON s.id=a.id ORDER BY a.created_ms DESC LIMIT 200",
        )?;
        let decidable = may_decide_sudo(&actor);
        let mut rows: Vec<serde_json::Value> = q
            .query_map([], |r| {
                // Only its record makes it a sudo request: an agent can give `approve` any tool name.
                let sudo = match r.get::<_, Option<String>>(9)? {
                    Some(runner) => json!({"runner": runner, "run_as": r.get::<_, String>(10)?,
                                           "reason": r.get::<_, String>(11)?, "decidable": decidable}),
                    None => serde_json::Value::Null,
                };
                Ok(json!({
                    "sudo": sudo,
                    "id": r.get::<_, String>(0)?, "task_id": r.get::<_, String>(1)?, "agent_id": r.get::<_, String>(2)?,
                    "agent": r.get::<_, String>(3)?, "tool_name": r.get::<_, String>(4)?,
                    "input": serde_json::from_str::<serde_json::Value>(&r.get::<_, String>(5)?).unwrap_or_default(),
                    "status": r.get::<_, String>(6)?, "reason": r.get::<_, Option<String>>(7)?, "created_ms": r.get::<_, i64>(8)?,
                    "blocked_by": r.get::<_, Option<String>>(12)?,
                }))
            })?
            .collect::<Result<_, _>>()?;
        rows.retain(|r| seen_task(c, &actor, r["task_id"].as_str().unwrap_or_default()).is_ok());
        Ok(Json(json!(rows)))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    allow: bool,
    reason: Option<String>,
}

/// Root in a runner's VM reaches every project's runs there: only an admin decides about it, and
/// never a service key.
fn may_decide_sudo(actor: &Actor) -> bool {
    actor.kind == ActorKind::Human && actor.can(Permission::ManageCompany, None)
}

/// A person allows or denies an agent's request; the agent is woken to continue, unless its call
/// is waiting for the decision.
async fn decide_approval(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(d): Json<Decision>,
) -> ApiResult<StatusCode> {
    let sched = st.sched.clone();
    let wake = db(&st, move |c| {
        let row: Option<(String, String, String)> = c
            .query_row(
                "SELECT task_id, agent_id, status FROM approvals WHERE id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (task_id, agent_id, status) = row.ok_or_else(|| ApiError::NotFound(format!("approval {id}")))?;
        let task = task_or_404(c, &task_id)?;
        check(c, &actor, Permission::WriteTasks, task.project_id.as_deref())?;
        // A personal agent's requests are its person's to decide.
        may_use_agent(c, &actor, &agent_id)?;
        let tx = c.transaction()?;
        let sudo = super::sudo::waiting(&tx, &id)?;
        if sudo.is_some() && !may_decide_sudo(&actor) {
            return Err(ApiError::Forbidden);
        }
        if status != "pending" {
            return Err(bad("this request was already decided"));
        }
        // A waiting call answers with the decision; otherwise the wake below hands it over, and a
        // call of an ended run must not see it any more.
        let answered = super::approvals::waiting(&tx, &id, &sched)?;
        let verdict = if d.allow { "allowed" } else { "denied" };
        tx.execute(
            "UPDATE approvals SET status=?2, reason=?3, decided_by=?4, decided_ms=?5,
               waiting_run=CASE WHEN ?6 THEN waiting_run END WHERE id=?1",
            params![id, verdict, d.reason, actor.id, now_ms(), answered],
        )?;
        let still_pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM approvals WHERE task_id=?1 AND status='pending'
                           AND id NOT IN (SELECT id FROM sudo_commands))",
            [&task_id],
            |r| r.get(0),
        )?;
        if !still_pending {
            tx.execute(
                "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='approval' AND resolved_ms IS NULL",
                params![task_id, now_ms()],
            )?;
        }
        if sudo.is_some() {
            if !d.allow {
                super::sudo::deny(&tx, &id)?;
            }
            super::sudo::settle_inbox(&tx, &task_id)?;
        }
        audit::record(
            &tx,
            actor.who(),
            "approval.decide",
            &id,
            &json!({"allow": d.allow, "reason": d.reason}),
        )?;
        tx.commit()?;
        Ok((sudo != Some(true) && !answered).then_some((agent_id, task_id)))
    })
    .await?;
    st.sched.sudo_wake.notify_waiters();
    if let Some((agent, task)) = wake {
        st.sched.enqueue(&agent, &task, "approval").await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_plans(State(st): S, actor: Actor) -> ApiResult<Json<Vec<serde_json::Value>>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut q = c.prepare(
            "SELECT p.id, p.task_id, t.title, a.name, p.summary, p.steps, p.status, p.reason, p.created_ms
             FROM plans p JOIN tasks t ON t.id=p.task_id JOIN agents a ON a.id=p.agent_id
             ORDER BY p.status='pending' DESC, p.created_ms DESC LIMIT 100",
        )?;
        let mut rows: Vec<serde_json::Value> = q
            .query_map([], |r| {
                let steps: String = r.get(5)?;
                Ok(
                    json!({"id": r.get::<_, String>(0)?, "task_id": r.get::<_, String>(1)?, "task_title": r.get::<_, String>(2)?,
                           "agent": r.get::<_, String>(3)?, "summary": r.get::<_, String>(4)?,
                           "steps": serde_json::from_str::<serde_json::Value>(&steps).unwrap_or_default(),
                           "status": r.get::<_, String>(6)?, "reason": r.get::<_, Option<String>>(7)?, "created_ms": r.get::<_, i64>(8)?}),
                )
            })?
            .collect::<Result<_, _>>()?;
        rows.retain(|r| seen_task(c, &actor, r["task_id"].as_str().unwrap_or_default()).is_ok());
        Ok(Json(rows))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanDecision {
    approve: bool,
    reason: Option<String>,
}

/// A person approves a manager's plan (its sub-tasks are created as the agent's) or rejects it;
/// either way the agent is woken with the decision.
async fn decide_plan(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(d): Json<PlanDecision>,
) -> ApiResult<StatusCode> {
    if actor.kind != ActorKind::Human {
        return Err(ApiError::Forbidden);
    }
    let (task, agent, steps) = db(&st, move |c| {
        let row: Option<(String, String, String, String)> = c
            .query_row(
                "SELECT task_id, agent_id, steps, status FROM plans WHERE id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (task_id, agent_id, steps, status) = row.ok_or_else(|| ApiError::NotFound(format!("plan {id}")))?;
        let task = task_or_404(c, &task_id)?;
        check(c, &actor, Permission::WriteTasks, task.project_id.as_deref())?;
        may_use_agent(c, &actor, &agent_id)?;
        if status != "pending" {
            return Err(bad("this plan was already decided"));
        }
        let parsed: Vec<serde_json::Value> = serde_json::from_str(&steps).map_err(anyhow::Error::from)?;
        if d.approve {
            // Everything that could stop a sub-task from being created is checked first, so an
            // approval never leaves half a plan behind (the plan stays pending instead).
            let a = store::get_agent(c, &agent_id)?.ok_or_else(|| bad("the proposing agent is gone"))?;
            let proposer = Actor {
                kind: ActorKind::Agent,
                id: a.id,
                name: a.name,
                role: None,
                scopes: Vec::new(),
            };
            for (i, step) in parsed.iter().enumerate() {
                if let Some(ag) = step["assignee_agent_id"].as_str()
                    && (store::get_agent(c, ag)?.is_none() || may_use_agent(c, &proposer, ag).is_err())
                {
                    return Err(bad(format!(
                        "step {}: its agent cannot take it any more; reject the plan",
                        i + 1
                    )));
                }
                if let Some(p) = step["assignee_user_id"].as_str()
                    && !may_take_tasks(c, p, task.project_id.as_deref())?
                {
                    return Err(bad(format!(
                        "step {}: its person left the company or may not work in this project; reject the plan",
                        i + 1
                    )));
                }
            }
        }
        let tx = c.transaction()?;
        let verdict = if d.approve { "approved" } else { "rejected" };
        tx.execute(
            "UPDATE plans SET status=?2, reason=?3, decided_by=?4, decided_ms=?5 WHERE id=?1",
            params![id, verdict, d.reason, actor.id, now_ms()],
        )?;
        tx.execute(
            "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='plan' AND resolved_ms IS NULL",
            params![task_id, now_ms()],
        )?;
        let note = match &d.reason {
            Some(r) if !r.trim().is_empty() => format!("Plan {verdict} by {}: {r}", actor.name),
            _ => format!("Plan {verdict} by {}.", actor.name),
        };
        store::insert_comment(&tx, &task_id, "human", Some(&actor.id), &note)?;
        audit::record(
            &tx,
            actor.who(),
            "plan.decide",
            &id,
            &json!({"approve": d.approve, "reason": d.reason}),
        )?;
        tx.commit()?;
        let steps = if d.approve { parsed } else { Vec::new() };
        Ok((task, agent_id, steps))
    })
    .await?;
    // The sub-tasks are the agent's own work items, so the agent creates them (and may manage them).
    // shortcut: created one by one after the decision commits; a failure midway leaves the earlier
    // ones and is reported to the person; a single transaction needs create_task_as split up.
    let agent_actor = db(&st, {
        let agent = agent.clone();
        move |c| {
            let a = store::get_agent(c, &agent)?.ok_or_else(|| ApiError::NotFound(format!("agent {agent}")))?;
            Ok(Actor {
                kind: ActorKind::Agent,
                id: a.id,
                name: a.name,
                role: None,
                scopes: Vec::new(),
            })
        }
    })
    .await?;
    let created = create_plan_steps(&st, agent_actor, &task, &steps).await;
    // The agent hears of the decision in any case, also when creating a step failed.
    st.sched.enqueue(&agent, &task.id, "approval").await?;
    if let Err(e) = created {
        let (tid, msg) = (task.id.clone(), format!("Creating the plan's sub-tasks stopped: {e:?}"));
        db(&st, move |c| Ok(store::insert_comment(c, &tid, "system", None, &msg)?)).await?;
        return Err(e);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn create_plan_steps(
    st: &WorkerState,
    agent_actor: Actor,
    task: &store::Task,
    steps: &[serde_json::Value],
) -> ApiResult<()> {
    let mut created: Vec<String> = Vec::new();
    for step in steps {
        let depends_on = step["after"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|i| created.get(i.as_u64()? as usize).cloned())
                    .collect()
            })
            .unwrap_or_default();
        let n = NewTask {
            title: step["title"].as_str().unwrap_or_default().to_owned(),
            description: step["description"].as_str().unwrap_or_default().to_owned(),
            assignee_agent_id: step["assignee_agent_id"].as_str().map(str::to_owned),
            assignee_user_id: step["assignee_user_id"].as_str().map(str::to_owned),
            project_id: task.project_id.clone(),
            department_id: step["department_id"].as_str().map(str::to_owned),
            goal_id: task.goal_id.clone(),
            parent_task_id: Some(task.id.clone()),
            depends_on,
            ..Default::default()
        };
        created.push(create_task_as(st, agent_actor.clone(), n).await?.id);
    }
    Ok(())
}

/// The secrets applying a proposal would grant (`target`: none for a new agent).
fn proposal_grants(c: &Connection, target: Option<&str>, doc: &agents::AgentDoc) -> anyhow::Result<Vec<String>> {
    let old = match target {
        Some(id) => agents::doc_of(c, id)?.map(|d| d.front.secrets).unwrap_or_default(),
        None => vec![],
    };
    grants::newly_listed(c, &old, &doc.front.secrets)
}

async fn list_proposals(State(st): S, actor: Actor) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| {
        see(&actor, &Object::Company)?;
        let mut q = c.prepare(
            "SELECT p.id, a.name, t.name, p.body, p.reason, p.status, p.created_ms, p.target_agent_id FROM proposals p
             JOIN agents a ON a.id=p.agent_id LEFT JOIN agents t ON t.id=p.target_agent_id
             ORDER BY p.created_ms DESC LIMIT 200",
        )?;
        let mut rows: Vec<(serde_json::Value, Option<String>)> = q
            .query_map([], |r| {
                let target = r.get::<_, Option<String>>(2)?;
                let body = r.get::<_, String>(3)?;
                // No target: a new agent, named in its AGENT.md.
                let new_agent = target.is_none().then(|| agents::parse(&body).ok().map(|d| d.front.name)).flatten();
                let proposal = json!({
                    "id": r.get::<_, String>(0)?, "from": r.get::<_, String>(1)?, "target": target, "new_agent": new_agent,
                    "agent_md": body, "reason": r.get::<_, String>(4)?, "status": r.get::<_, String>(5)?,
                    "created_ms": r.get::<_, i64>(6)?,
                });
                Ok((proposal, r.get(7)?))
            })?
            .collect::<Result<_, _>>()?;
        for (p, target) in &mut rows {
            if p["status"] != "pending" {
                continue;
            }
            // An AGENT.md that no longer parses cannot be applied, so it grants nothing.
            if let Ok(doc) = agents::parse(p["agent_md"].as_str().unwrap_or_default()) {
                p["grants"] = json!(proposal_grants(c, target.as_deref(), &doc)?);
            }
        }
        let rows: Vec<serde_json::Value> = rows.into_iter().map(|(p, _)| p).collect();
        Ok(Json(json!(rows)))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposalDecision {
    apply: bool,
    /// The secrets the approver was shown; applying grants no others.
    #[serde(default)]
    grants: Vec<String>,
}

/// A person applies (as a new revision under their name) or rejects an agent's proposal.
async fn decide_proposal(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(d): Json<ProposalDecision>,
) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageAgents, None)?;
        let row = c
            .query_row(
                "SELECT target_agent_id, body, status, task_id, agent_id, base_rev FROM proposals WHERE id=?1",
                [&id],
                |r| {
                    let target: Option<String> = r.get(0)?;
                    let task: Option<String> = r.get(3)?;
                    Ok((
                        target,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        task,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                    ))
                },
            )
            .optional()?;
        let (target, body, status, task, proposer, base_rev) =
            row.ok_or_else(|| ApiError::NotFound(format!("proposal {id}")))?;
        if status != "pending" {
            return Err(bad("this proposal was already decided"));
        }
        let tx = c.transaction()?;
        if d.apply {
            let doc = agents::parse(&body).map_err(bad)?;
            // Applied over a newer revision, it would undo that change, e.g. a revoked secret.
            if let Some(id) = target.as_deref()
                && base_rev != Some(agents::latest_rev(&tx, id)?)
            {
                return Err(ApiError::Conflict(
                    "AGENT.md changed since this was proposed; reject it, the agent can propose again".into(),
                ));
            }
            let unseen: Vec<String> = proposal_grants(&tx, target.as_deref(), &doc)?
                .into_iter()
                .filter(|n| !d.grants.contains(n))
                .collect();
            if !unseen.is_empty() {
                return Err(ApiError::Conflict(format!(
                    "applying would also grant the secrets {}; reload and decide again",
                    unseen.join(", ")
                )));
            }
            // A proposed new agent starts in its proposer's department.
            let department: Option<String> = match target {
                Some(_) => None,
                None => tx
                    .query_row("SELECT department_id FROM agents WHERE id=?1", [&proposer], |r| {
                        r.get(0)
                    })
                    .optional()?,
            };
            save_and_grant(&tx, &actor, target.as_deref(), &doc, department.as_deref())?;
        }
        tx.execute(
            "UPDATE proposals SET status=?2, decided_by=?3, decided_ms=?4 WHERE id=?1",
            params![id, if d.apply { "applied" } else { "rejected" }, actor.id, now_ms()],
        )?;
        if let Some(t) = task {
            // One inbox item covers the task's proposals: it stays until the last one is decided.
            tx.execute(
                "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='agent_change' AND resolved_ms IS NULL
                   AND NOT EXISTS(SELECT 1 FROM proposals WHERE task_id=?1 AND status='pending')",
                params![t, now_ms()],
            )?;
        }
        audit::record(&tx, actor.who(), "proposal.decide", &id, &json!({"apply": d.apply}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ---- agent memory (spec §10: readable and editable in the UI) --------------------------------------

/// A memory file name: one path component, no hidden files.
fn memory_file(st: &WorkerState, agent: &str, file: &str) -> ApiResult<std::path::PathBuf> {
    let ok = !file.is_empty()
        && !file.starts_with('.')
        && file.len() <= 128
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if !ok {
        return Err(bad("memory file names use letters, digits and _ - ."));
    }
    Ok(st.sched.agent_memory_dir(agent).join(file))
}

/// The agent, for reading its memory; writing it needs `manage` as well.
async fn agent_exists(st: &WorkerState, actor: Actor, id: &str, manage: bool) -> ApiResult<()> {
    let id = id.to_owned();
    db(st, move |c| {
        see(&actor, &Object::Agent(&id))?;
        if manage {
            check(c, &actor, Permission::ManageAgents, None)?;
        }
        store::get_agent(c, &id)?
            .map(|_| ())
            .ok_or(ApiError::NotFound(format!("agent {id}")))
    })
    .await
}

/// Writes a file without following a symlink at its name (O_NOFOLLOW): the agent owns the
/// directory and could point a name at the company's key or database.
async fn write_no_follow(path: &std::path::Path, data: Vec<u8>) -> ApiResult<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .mode(0o600)
            .open(&path)?;
        f.write_all(&data)
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(|e| bad(format!("cannot write this memory file: {e}")))
}

async fn list_memory(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<Json<Vec<serde_json::Value>>> {
    agent_exists(&st, actor, &id, false).await?;
    let mut out = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(st.sched.agent_memory_dir(&id)).await {
        while let Ok(Some(e)) = rd.next_entry().await {
            let meta = e.metadata().await.map_err(anyhow::Error::from)?;
            if meta.is_file() {
                out.push(json!({"name": e.file_name().to_string_lossy(), "bytes": meta.len()}));
            }
        }
    }
    out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(Json(out))
}

async fn read_memory(State(st): S, actor: Actor, Path((id, file)): Path<(String, String)>) -> ApiResult<Response> {
    agent_exists(&st, actor, &id, false).await?;
    let path = memory_file(&st, &id, &file)?;
    // The agent can write this directory: open without following a link it planted (also not
    // one swapped in after a check), and only a regular file.
    let text = tokio::task::spawn_blocking(move || -> Option<String> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(&path)
            .ok()?;
        if !f.metadata().ok()?.is_file() {
            return None;
        }
        let mut s = String::new();
        f.read_to_string(&mut s).ok()?;
        Some(s)
    })
    .await
    .map_err(anyhow::Error::from)?;
    match text {
        Some(text) => Ok(([("content-type", "text/markdown; charset=utf-8")], text).into_response()),
        None => Err(ApiError::NotFound(format!("memory file {file}"))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryBody {
    text: String,
}

async fn write_memory(
    State(st): S,
    actor: Actor,
    Path((id, file)): Path<(String, String)>,
    Json(b): Json<MemoryBody>,
) -> ApiResult<StatusCode> {
    let who = (actor.kind, actor.id.clone());
    agent_exists(&st, actor, &id, true).await?;
    let path = memory_file(&st, &id, &file)?;
    tokio::fs::create_dir_all(st.sched.agent_memory_dir(&id))
        .await
        .map_err(anyhow::Error::from)?;
    write_no_follow(&path, b.text.into_bytes()).await?;
    let target = format!("{id}/{file}");
    db(&st, move |c| {
        audit::record(
            c,
            audit::Who {
                kind: who.0.as_str(),
                id: &who.1,
            },
            "agent.memory.write",
            &target,
            &json!({}),
        )?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ---- secrets (spec §9): values go in, never come out ----------------------------------------------

fn vault(st: &WorkerState) -> ApiResult<Arc<super::secrets::Vault>> {
    st.sched
        .vault()
        .cloned()
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("this worker has no secret store")))
}

async fn list_secrets(State(st): S, actor: Actor) -> ApiResult<Json<Vec<super::secrets::SecretInfo>>> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        Ok(Json(super::secrets::list(c)?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretBody {
    value: String,
}

async fn put_secret(
    State(st): S,
    actor: Actor,
    Path(name): Path<String>,
    Json(b): Json<SecretBody>,
) -> ApiResult<StatusCode> {
    if !super::secrets::valid_name(&name) {
        return Err(bad("secret names use letters, digits and _ - . :"));
    }
    if super::credentials::is_credential(&name) {
        return Err(bad("Claude credentials are set under Admin → Claude access"));
    }
    if hosts::is_key_secret(&name) {
        return Err(bad(
            "a remote host's key is made on the server when the host is added under Company → Remote hosts",
        ));
    }
    if runners::is_password_secret(&name) {
        return Err(bad(
            "a runner's password is set when the runner pairs (hyperhq mac setup)",
        ));
    }
    if gates::is_gate_secret(&name) {
        return Err(bad(
            "an approval gate's credentials and keys are kept by HyperHQ itself",
        ));
    }
    let v = vault(&st)?;
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        v.put(&tx, &name, &b.value, actor.who())?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn delete_secret(State(st): S, actor: Actor, Path(name): Path<String>) -> ApiResult<StatusCode> {
    if super::credentials::is_credential(&name) {
        return Err(bad("Claude credentials are removed under Admin → Claude access"));
    }
    if hosts::is_key_secret(&name) {
        return Err(bad(
            "a remote host's key goes with its host under Company → Remote hosts",
        ));
    }
    if runners::is_password_secret(&name) {
        return Err(bad("a runner's password goes with its runner under Company → Runners"));
    }
    if gates::is_gate_secret(&name) {
        return Err(bad("an approval gate's credentials and keys go with their request"));
    }
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        if !super::secrets::delete(&tx, &name, actor.who())? {
            return Err(ApiError::NotFound(format!("secret {name}")));
        }
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

// ---- Claude credentials for runs (spec 2026-11-12): ordered lists, values write-only ------------

/// The company's list and each department's, and which credential runs use now and why.
async fn get_credentials(State(st): S, actor: Actor) -> ApiResult<Json<serde_json::Value>> {
    use super::credentials as cr;
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let now = now_ms();
        let statuses = |dept: Option<&str>| -> anyhow::Result<Vec<cr::Status>> {
            cr::list(c, dept)?.iter().map(|x| cr::status(c, x, now)).collect()
        };
        let mut depts = Vec::new();
        for d in departments::list(c)? {
            depts.push(json!({
                "id": d.id,
                "name": d.name,
                "list": statuses(Some(&d.id))?,
                "active": cr::active(c, Some(&d.id), now)?,
            }));
        }
        Ok(Json(json!({
            "company": statuses(None)?,
            "active": cr::active(c, None, now)?,
            "departments": depts,
        })))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewCredential {
    kind: String,
    value: String,
    label: Option<String>,
    department_id: Option<String>,
}

/// Appends a credential to the end of the company's or a department's list.
async fn create_credential(
    State(st): S,
    actor: Actor,
    Json(b): Json<NewCredential>,
) -> ApiResult<(StatusCode, Json<super::credentials::Credential>)> {
    let v = vault(&st)?;
    let cred = db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if let Some(d) = &b.department_id {
            department_or_404(c, d)?;
        }
        let tx = c.transaction()?;
        let cred = super::credentials::add(
            &v,
            &tx,
            b.department_id.as_deref(),
            &b.kind,
            b.label.as_deref(),
            &b.value,
            actor.who(),
        )
        .map_err(|e| bad(format!("{e:#}")))?;
        tx.commit()?;
        Ok(cred)
    })
    .await?;
    st.sched.poke();
    Ok((StatusCode::CREATED, Json(cred)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialPatch {
    value: Option<String>,
    label: Option<String>,
}

/// A new value (it also ends a used-up state) or a new label.
async fn patch_credential(
    State(st): S,
    actor: Actor,
    Path(id): Path<String>,
    Json(b): Json<CredentialPatch>,
) -> ApiResult<StatusCode> {
    let v = vault(&st)?;
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if id == super::credentials::LOGIN || super::credentials::get(c, &id)?.is_none() {
            return Err(ApiError::NotFound(format!("credential {id}")));
        }
        let tx = c.transaction()?;
        if let Some(value) = &b.value {
            super::credentials::set_value(&v, &tx, &id, value, actor.who()).map_err(|e| bad(format!("{e:#}")))?;
        }
        if let Some(label) = &b.label {
            super::credentials::rename(&tx, &id, label, actor.who()).map_err(|e| bad(format!("{e:#}")))?;
        }
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await?;
    st.sched.poke();
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_credential(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        if !super::credentials::remove(&tx, &id, actor.who())? {
            return Err(ApiError::NotFound(format!("credential {id}")));
        }
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialOrder {
    department_id: Option<String>,
    ids: Vec<String>,
}

/// A level's new order: every credential of that list, top first.
async fn order_credentials(State(st): S, actor: Actor, Json(b): Json<CredentialOrder>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if let Some(d) = &b.department_id {
            department_or_404(c, d)?;
        }
        let tx = c.transaction()?;
        super::credentials::reorder(&tx, b.department_id.as_deref(), &b.ids, actor.who())
            .map_err(|e| bad(format!("{e:#}")))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await?;
    st.sched.poke();
    Ok(StatusCode::NO_CONTENT)
}

/// "Use again": an admin added credit, so the credential is tried again.
async fn reset_credential(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        if super::credentials::get(c, &id)?.is_none() {
            return Err(ApiError::NotFound(format!("credential {id}")));
        }
        if super::credentials::clear(c, &id)? {
            audit::record(c, actor.who(), "credential.reset", &id, &json!({}))?;
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await?;
    st.sched.poke();
    Ok(StatusCode::NO_CONTENT)
}

// ---- service keys (spec §8) ---------------------------------------------------------------------

pub const KEY_SCOPES: &[&str] = &[
    "tasks:read",
    "tasks:write",
    "comments:write",
    "agents:read",
    "runs:read",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewKey {
    name: String,
    scopes: Vec<String>,
}

/// Creates a scoped key for scripts. The token is returned once and stored only as a hash.
async fn create_key(
    State(st): S,
    actor: Actor,
    Json(k): Json<NewKey>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    if k.name.trim().is_empty() || k.scopes.is_empty() {
        return Err(bad("name and at least one scope are required"));
    }
    if let Some(bad_scope) = k.scopes.iter().find(|s| !KEY_SCOPES.contains(&s.as_str())) {
        return Err(bad(format!(
            "unknown scope {bad_scope:?}; known: {}",
            KEY_SCOPES.join(", ")
        )));
    }
    let (plain, _) = crate::auth::new_token();
    let token = format!("ghq_sk_{}_{plain}", st.company);
    let hash = crate::auth::sha256_hex(&token);
    let id = crate::db::new_id();
    let key_id = id.clone();
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO service_keys(id, name, scopes, token_hash, created_by, created_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![key_id, k.name, serde_json::to_string(&k.scopes).map_err(anyhow::Error::from)?, hash, actor.id, now_ms()],
        )?;
        audit::record(&tx, actor.who(), "service_key.create", &key_id, &json!({"name": k.name, "scopes": k.scopes}))?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    Ok((StatusCode::CREATED, Json(json!({"id": id, "token": token}))))
}

async fn list_keys(State(st): S, actor: Actor) -> ApiResult<Json<serde_json::Value>> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let mut q = c.prepare(
            "SELECT id, name, scopes, created_by, created_ms, last_used_ms, revoked_ms FROM service_keys ORDER BY created_ms",
        )?;
        let rows: Vec<serde_json::Value> = q
            .query_map([], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?,
                    "scopes": serde_json::from_str::<serde_json::Value>(&r.get::<_, String>(2)?).unwrap_or_default(),
                    "created_by": r.get::<_, String>(3)?, "created_ms": r.get::<_, i64>(4)?,
                    "last_used_ms": r.get::<_, Option<i64>>(5)?, "revoked_ms": r.get::<_, Option<i64>>(6)?,
                }))
            })?
            .collect::<Result<_, _>>()?;
        Ok(Json(json!(rows)))
    })
    .await
}

async fn revoke_key(State(st): S, actor: Actor, Path(id): Path<String>) -> ApiResult<StatusCode> {
    db(&st, move |c| {
        check(c, &actor, Permission::ManageCompany, None)?;
        let tx = c.transaction()?;
        let n = tx.execute(
            "UPDATE service_keys SET revoked_ms=?2 WHERE id=?1 AND revoked_ms IS NULL",
            params![id, now_ms()],
        )?;
        if n == 0 {
            return Err(ApiError::NotFound(format!("active key {id}")));
        }
        audit::record(&tx, actor.who(), "service_key.revoke", &id, &json!({}))?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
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

    const ADMIN: &str = "u-admin";
    const FRONT: &str = "front-secret-for-tests";

    fn app() -> (Router, Arc<WorkerState>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Some(crate::worker::scheduler::SecretSetup {
            vault: Arc::new(crate::worker::secrets::Vault::open(&dir.path().join("secret.key")).unwrap()),
            root: dir.path().join("run-secrets"),
        });
        let cfg = SchedulerConfig {
            limits: Limits::default(),
            // Mirror `<data>/companies/<slug>` so the temp dir is HyperHQ's data, not its parent.
            tasks_dir: dir.path().join("companies/lab/tasks"),
            env: vec![],
            minute: Duration::from_secs(60),
            sigint_grace: Duration::from_millis(100),
            sigterm_grace: Duration::from_millis(100),
            chat_idle: Duration::from_secs(600),
            mcp: None,
            sandbox: None,
            allow_unsandboxed_runners: true,
            secrets,
        };
        let sched = Scheduler::new(
            Db::new(open_memory(COMPANY_MIGRATIONS).unwrap()),
            cfg,
            Arc::new(ClaudeCli {
                bin: "/nonexistent".into(),
            }),
        );
        let st = Arc::new(WorkerState::new("lab", sched));
        st.set_front_hash(Some(crate::auth::sha256_hex(FRONT)));
        (router(st.clone()), st, dir)
    }

    async fn call_as(
        app: &Router,
        user: Option<(&str, bool)>,
        method: &str,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some((id, admin)) = user {
            req = req
                .header("x-hyperhq-front", FRONT)
                .header("x-hyperhq-user-id", id)
                .header("x-hyperhq-user-name", id)
                .header("x-hyperhq-instance-admin", if admin { "1" } else { "0" });
        }
        let body = if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        };
        let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    /// As the instance admin.
    async fn call(app: &Router, method: &str, uri: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        call_as(app, Some((ADMIN, true)), method, uri, body).await
    }

    async fn member(app: &Router, user: &str, role: &str) {
        let (s, _) = call(
            app,
            "PUT",
            &format!("/members/{user}"),
            json!({"name": user, "role": role}),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }

    async fn queued(st: &WorkerState) -> i64 {
        st.sched
            .db()
            .call(|c| store::count_by_status(c, "queued"))
            .await
            .unwrap()
    }

    async fn agent_id(app: &Router, name: &str) -> String {
        let (s, a) = call(
            app,
            "POST",
            "/agents",
            json!({"name": name, "model": "m", "prompt": "p"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        a["id"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn create_task_with_assignee_enqueues_run() {
        let (app, st, _d) = app();
        let a = agent_id(&app, "a").await;
        let (s, task) = call(&app, "POST", "/tasks", json!({"title":"t","assignee_agent_id": a})).await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(task["status"], "open");
        assert_eq!(queued(&st).await, 1);
        let (s, _) = call(&app, "POST", "/tasks", json!({"title":"t","assignee_agent_id":"nope"})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    /// A person's request with a raw body, as the task file routes take and give.
    async fn raw(app: &Router, user: &str, method: &str, uri: &str, body: Vec<u8>) -> axum::response::Response {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/octet-stream")
            .header("x-hyperhq-front", FRONT)
            .header("x-hyperhq-user-id", user)
            .header("x-hyperhq-user-name", user)
            .header("x-hyperhq-instance-admin", if user == ADMIN { "1" } else { "0" });
        app.clone().oneshot(req.body(Body::from(body)).unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn people_attach_files_to_a_task() {
        let (app, st, _d) = app();
        let (_, task) = call(&app, "POST", "/tasks", json!({"title": "t"})).await;
        let base = format!("/tasks/{}/files", task["id"].as_str().unwrap());
        let file = format!("{base}/%C3%9Cber%20sicht.txt");
        let put = |uri: String, body: Vec<u8>| {
            let app = app.clone();
            async move { raw(&app, ADMIN, "PUT", &uri, body).await.status() }
        };
        assert_eq!(put(file.clone(), b"hello".to_vec()).await, StatusCode::NO_CONTENT);
        let (_, list) = call(&app, "GET", &base, json!(null)).await;
        assert_eq!(
            (&list[0]["path"], &list[0]["bytes"]),
            (&json!("Über sicht.txt"), &json!(5))
        );
        let got = raw(&app, ADMIN, "GET", &file, vec![]).await;
        assert_eq!(got.status(), StatusCode::OK);
        assert_eq!(got.headers()["content-type"], "text/plain; charset=utf-8");
        assert!(got.headers().contains_key("content-security-policy"));
        let disposition = got.headers()["content-disposition"].to_str().unwrap().to_owned();
        assert!(
            disposition.ends_with("filename*=UTF-8''%C3%9Cber%20sicht.txt"),
            "{disposition}"
        );
        assert_eq!(&got.into_body().collect().await.unwrap().to_bytes()[..], b"hello");

        assert_eq!(put(file.clone(), b"x".to_vec()).await, StatusCode::CONFLICT);
        for bad in ["a%2Fb", ".x", "a%0Ab"] {
            assert_eq!(
                put(format!("{base}/{bad}"), vec![]).await,
                StatusCode::BAD_REQUEST,
                "{bad}"
            );
        }
        let max = super::super::files::MAX_FILE;
        assert_eq!(
            put(format!("{base}/huge"), vec![0; max + 1]).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        // Far above axum's 2 MB default.
        assert_eq!(put(format!("{base}/big"), vec![0; max]).await, StatusCode::NO_CONTENT);
        assert_eq!(
            put(format!("{base}/big2"), vec![0; max]).await,
            StatusCode::CONFLICT,
            "over the total"
        );
        assert_eq!(put("/tasks/nope/files/a".into(), vec![]).await, StatusCode::NOT_FOUND);

        assert_eq!(call(&app, "DELETE", &file, json!(null)).await.0, StatusCode::NO_CONTENT);
        assert_eq!(call(&app, "DELETE", &file, json!(null)).await.0, StatusCode::NOT_FOUND);
        assert_eq!(call(&app, "GET", &file, json!(null)).await.0, StatusCode::NOT_FOUND);
        let actions: Vec<String> = st
            .sched
            .db()
            .call(|c| {
                let mut q = c.prepare("SELECT action FROM audit WHERE action LIKE 'task.file%' ORDER BY rowid")?;
                Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(actions, ["task.file_add", "task.file_add", "task.file_remove"]);
    }

    #[tokio::test]
    async fn only_writers_attach_files() {
        let (app, _st, _d) = app();
        member(&app, "w", "member").await;
        member(&app, "r", "member").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        for (user, right) in [("w", "write"), ("r", "read")] {
            let uri = format!("/projects/{pid}/rights/{user}");
            call(&app, "PUT", &uri, json!({"right": right})).await;
        }
        let (_, task) = call(&app, "POST", "/tasks", json!({"title": "t", "project_id": pid})).await;
        let base = format!("/tasks/{}/files", task["id"].as_str().unwrap());
        let file = format!("{base}/a.txt");
        let status = |user: &'static str, method: &'static str, uri: String| {
            let app = app.clone();
            async move { raw(&app, user, method, &uri, b"a".to_vec()).await.status() }
        };
        assert_eq!(status("w", "PUT", file.clone()).await, StatusCode::NO_CONTENT);
        assert_eq!(status("r", "GET", base.clone()).await, StatusCode::OK);
        assert_eq!(status("r", "GET", file.clone()).await, StatusCode::OK);
        assert_eq!(status("r", "PUT", format!("{base}/b")).await, StatusCode::FORBIDDEN);
        assert_eq!(status("r", "DELETE", file.clone()).await, StatusCode::FORBIDDEN);
        assert_eq!(status("stranger", "GET", file.clone()).await, StatusCode::NOT_FOUND);
        assert_eq!(
            status("stranger", "PUT", format!("{base}/b")).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(status("w", "DELETE", file).await, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn a_task_can_be_created_without_starting() {
        let (app, st, _d) = app();
        let a = agent_id(&app, "a").await;
        let create = |body: serde_json::Value| {
            let app = app.clone();
            async move {
                let (s, task) = call(&app, "POST", "/tasks?start=later", body).await;
                assert_eq!(s, StatusCode::CREATED);
                format!("/tasks/{}", task["id"].as_str().unwrap())
            }
        };
        let first = create(json!({"title": "t", "assignee_agent_id": a})).await;
        assert_eq!(queued(&st).await, 0);
        let start = |task: String| {
            let app = app.clone();
            async move { call(&app, "POST", &format!("{task}/start"), json!(null)).await.0 }
        };
        assert_eq!(start(first.clone()).await, StatusCode::NO_CONTENT);
        assert_eq!(queued(&st).await, 1);
        assert_eq!(start(first.clone()).await, StatusCode::NO_CONTENT);
        assert_eq!(queued(&st).await, 1, "once");

        let blocker = first.rsplit('/').next().unwrap();
        let waits = create(json!({"title": "w", "assignee_agent_id": a, "depends_on": [blocker]})).await;
        assert_eq!(start(waits).await, StatusCode::NO_CONTENT);
        assert_eq!(queued(&st).await, 1, "dependencies come first");

        // A department inbox led by an agent: the lead is woken by the start, not by the creation.
        let lead = agent_id(&app, "lead").await;
        let (_, ops) = call(&app, "POST", "/departments", json!({"name": "ops"})).await;
        let ops = ops["id"].as_str().unwrap().to_owned();
        let uri = format!("/departments/{ops}");
        call(&app, "PATCH", &uri, json!({"lead_agent_id": lead})).await;
        let inbox = create(json!({"title": "i", "department_id": ops})).await;
        assert_eq!(queued(&st).await, 1);
        assert_eq!(start(inbox).await, StatusCode::NO_CONTENT);
        assert_eq!(queued(&st).await, 2);
    }

    #[tokio::test]
    async fn an_agent_with_a_blocked_task_is_listed_blocked() {
        let (app, _st, _d) = app();
        let a = agent_id(&app, "a").await;
        agent_id(&app, "b").await;
        let (_, task) = call(&app, "POST", "/tasks", json!({"title":"t","assignee_agent_id": a})).await;
        let blocked = |list: serde_json::Value| -> Vec<(String, bool)> {
            list.as_array()
                .unwrap()
                .iter()
                .map(|a| (a["name"].as_str().unwrap().to_owned(), a["blocked"].as_bool().unwrap()))
                .collect()
        };
        let uri = format!("/tasks/{}", task["id"].as_str().unwrap());
        let (s, _) = call(&app, "PATCH", &uri, json!({"status": "blocked"})).await;
        assert_eq!(s, StatusCode::OK);
        let (_, list) = call(&app, "GET", "/agents", json!(null)).await;
        assert_eq!(blocked(list), [("a".into(), true), ("b".into(), false)]);
        call(&app, "PATCH", &uri, json!({"status": "in_progress"})).await;
        let (_, list) = call(&app, "GET", "/agents", json!(null)).await;
        assert_eq!(blocked(list), [("a".into(), false), ("b".into(), false)]);
    }

    #[tokio::test]
    async fn tasks_are_unread_until_a_person_opens_them() {
        let (app, st, _d) = app();
        member(&app, "bob", "member").await;
        // Every task counts, not only those after the migration ran.
        st.sched
            .db()
            .call(|c| Ok(c.execute("UPDATE meta SET value='0' WHERE key='task_reads_since'", [])?))
            .await
            .unwrap();
        let bob = Some(("bob", false));
        let unread = |user: Option<(&'static str, bool)>| {
            let app = app.clone();
            async move {
                let (s, list) = call_as(&app, user, "GET", "/tasks", json!(null)).await;
                assert_eq!(s, StatusCode::OK);
                (
                    list[0]["unread"].as_bool().unwrap(),
                    list[0]["activity_ms"].as_i64().unwrap(),
                )
            }
        };
        let (_, task) = call(&app, "POST", "/tasks", json!({"title": "t"})).await;
        let id = task["id"].as_str().unwrap().to_owned();
        let uri = format!("/tasks/{id}");
        // The creator has seen it, the others have not.
        assert!(!unread(Some((ADMIN, true))).await.0);
        assert!(unread(bob).await.0);
        assert_eq!(call_as(&app, bob, "GET", &uri, json!(null)).await.0, StatusCode::OK);
        assert!(!unread(bob).await.0);

        // A comment is news to everyone but its writer, and the list's activity time.
        tokio::time::sleep(Duration::from_millis(2)).await;
        let (_, comment) = call(&app, "POST", &format!("{uri}/comments"), json!({"body": "hi"})).await;
        assert!(!unread(Some((ADMIN, true))).await.0);
        assert_eq!(unread(bob).await, (true, comment["created_ms"].as_i64().unwrap()));
        // Bob's own change does not hide the comment he has not read.
        tokio::time::sleep(Duration::from_millis(2)).await;
        assert_eq!(
            call_as(&app, bob, "PATCH", &uri, json!({"priority": "high"})).await.0,
            StatusCode::OK
        );
        assert!(unread(bob).await.0);

        // Marked by hand, both ways.
        let mark = |read: bool| call_as(&app, bob, "POST", "/tasks/read", json!({"ids": [id], "read": read}));
        assert_eq!(mark(true).await.0, StatusCode::NO_CONTENT);
        assert!(!unread(bob).await.0);
        assert_eq!(mark(false).await.0, StatusCode::NO_CONTENT);
        assert!(unread(bob).await.0);
        let (s, _) = call_as(&app, bob, "POST", "/tasks/read", json!({"ids": ["nope"], "read": true})).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_crashed_runs_retry_carries_its_due_time() {
        let (app, st, _d) = app();
        let a = agent_id(&app, "a").await;
        let (_, task) = call(&app, "POST", "/tasks", json!({"title":"t","assignee_agent_id": a})).await;
        let before = now_ms();
        // The test CLI does not exist: the run crashes at start and the retry policy queues the next one.
        assert_eq!(st.sched.tick().await.unwrap(), 1);
        let uri = format!("/tasks/{}/runs", task["id"].as_str().unwrap());
        let mut runs = json!([]);
        for _ in 0..500 {
            runs = call(&app, "GET", &uri, json!(null)).await.1;
            if runs.as_array().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            (&runs[0]["outcome"], &runs[1]["status"]),
            (&json!("crashed"), &json!("queued"))
        );
        assert!(runs[1]["not_before_ms"].as_i64().unwrap() > before, "{runs}");
    }

    #[tokio::test]
    async fn missing_identity_is_401_and_a_stranger_sees_nothing() {
        let (app, _st, _d) = app();
        assert_eq!(
            call_as(&app, None, "GET", "/tasks", json!(null)).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call_as(&app, Some(("stranger", false)), "GET", "/tasks", json!(null))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call_as(&app, Some(("stranger", false)), "GET", "/me", json!(null))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let (s, me) = call(&app, "GET", "/me", json!(null)).await;
        assert_eq!((s, me["role"].clone()), (StatusCode::OK, json!("admin")));
    }

    /// Every GET route, with what a person who is not in the company gets: 404 means the route
    /// asks `authz::visible`, 403 is an admin page (a right, not visibility) or `/me`.
    const READS: &[(&str, u16)] = &[
        ("/health", 200),
        ("/me", 403),
        ("/members", 404),
        ("/departments", 404),
        ("/credentials", 403),
        ("/grants", 404),
        ("/projects", 404),
        ("/projects/{id}", 404),
        ("/projects/{id}/rights", 404),
        ("/mission", 404),
        ("/goals", 404),
        ("/agents", 404),
        ("/templates", 404),
        ("/templates/sources", 404),
        ("/templates/sources/{id}/file", 404),
        ("/agents/{id}", 404),
        ("/agents/{id}/agent.md", 404),
        ("/agents/{id}/doc", 404),
        ("/agents/{id}/revisions", 404),
        ("/agents/{id}/memory", 404),
        ("/agents/{id}/memory/{file}", 404),
        ("/tasks", 404),
        ("/tasks/{id}", 404),
        ("/search", 404),
        ("/settings", 404),
        ("/documents", 404),
        ("/documents/{id}", 404),
        ("/documents/{id}/revisions", 404),
        ("/documents/{id}/revisions/{rev}", 404),
        ("/tasks/{id}/runs", 404),
        ("/tasks/{id}/artifacts", 404),
        ("/tasks/{id}/artifacts/{*path}", 404),
        ("/tasks/{id}/files", 404),
        ("/tasks/{id}/files/{name}", 404),
        ("/live", 404),
        ("/queue", 404),
        ("/timeline", 404),
        ("/runs/{id}", 404),
        ("/runs/{id}/events", 404),
        ("/inbox", 404),
        ("/approvals", 404),
        ("/proposals", 404),
        ("/plans", 404),
        ("/audit", 403),
        ("/usage", 404),
        ("/chats", 404),
        ("/chats/{id}", 404),
        ("/notes", 404),
        ("/notes/{id}", 404),
        ("/routines", 404),
        ("/nextcloud", 403),
        ("/gates", 403),
        ("/gate-requests", 404),
        ("/mails", 404),
        ("/skills", 404),
        ("/skills/{name}", 404),
        ("/connectors", 404),
        ("/hosts", 404),
        ("/runners", 404),
        ("/secrets", 403),
        ("/service-keys", 403),
    ];
    /// Nothing is seeded for these, so the admin gets 404 too and their rows prove nothing.
    const UNSEEDED: &[&str] = &[
        "/templates/sources/{id}/file",
        "/agents/{id}/memory/{file}",
        "/tasks/{id}/artifacts/{*path}",
        "/tasks/{id}/files/{name}",
        "/skills/{name}",
    ];

    #[tokio::test]
    async fn live_names_working_agents_and_hides_runs_the_reader_may_not_see() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let agent = agent_id(&app, "a").await;
        let chat = call(&app, "POST", "/chats", json!({"agent_id": agent})).await.1["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (a, ch) = (agent.clone(), chat.clone());
        st.sched
            .db()
            .call(move |c| {
                c.execute(
                    "INSERT INTO runs(id, agent_id, kind, trigger, status, attempt, not_before_ms, started_ms, created_ms, chat_id)
                     VALUES('r-live', ?1, 'chat', 'chat', 'running', 1, 0, 5, 0, ?2)",
                    params![a, ch],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let line = r#"{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":2,"output_tokens":3},"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"df -h"}}]}}"#;
        st.sched
            .note_progress("r-live", line.as_bytes(), &crate::stream::parse_line(line.as_bytes()));
        let (s, v) = call(&app, "GET", "/live", json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            v,
            json!([{"agent_id": agent, "kind": "chat", "started_ms": 5, "run_id": "r-live", "task_id": null,
                    "tokens": 5, "tool": "Bash(df -h)"}])
        );
        // Another member sees that the agent works, not on what: the chat is the admin's.
        let (_, v) = call_as(&app, Some(("m", false)), "GET", "/live", json!(null)).await;
        assert_eq!(
            v,
            json!([{"agent_id": agent, "kind": "chat", "started_ms": 5, "run_id": null, "task_id": null,
                    "tokens": null, "tool": null}])
        );
    }

    #[tokio::test]
    async fn timeline_lists_runs_and_waits_overlapping_the_range_and_members_decisions() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let agent = agent_id(&app, "a").await;
        let id = |v: (StatusCode, serde_json::Value)| v.1["id"].as_str().unwrap().to_owned();
        let task = id(call(&app, "POST", "/tasks", json!({"title": "t"})).await);
        let open = id(call(&app, "POST", "/tasks", json!({"title": "open"})).await);
        let chat = id(call(&app, "POST", "/chats", json!({"agent_id": agent})).await);
        // m's tasks: their open questions count as asked of m, the older one too.
        let asked = id(call_as(&app, Some(("m", false)), "POST", "/tasks", json!({"title": "asked"})).await);
        let early = id(call_as(&app, Some(("m", false)), "POST", "/tasks", json!({"title": "early"})).await);
        let (a, t, o, ch, q, e) = (
            agent.clone(),
            task.clone(),
            open.clone(),
            chat.clone(),
            asked.clone(),
            early.clone(),
        );
        st.sched
            .db()
            .call(move |c| {
                c.execute_batch(&format!(
                    "UPDATE tasks SET status='blocked' WHERE id='{o}';
                     INSERT INTO runs(id, agent_id, task_id, chat_id, kind, trigger, status, attempt, not_before_ms, created_ms, started_ms, ended_ms, outcome) VALUES
                       ('r-old',   '{a}', '{t}', NULL,   'task', 'x', 'finished', 1, 0, 0,    100,  200,  'success'),
                       ('r-span',  '{a}', '{t}', NULL,   'task', 'x', 'finished', 1, 0, 0,    900,  1100, 'error'),
                       ('r-ask',   '{a}', '{t}', NULL,   'task', 'x', 'finished', 1, 0, 0,    300,  400,  'waiting_human'),
                       ('r-woke',  '{a}', '{t}', NULL,   'task', 'x', 'queued',   1, 0, 1500, NULL, NULL, NULL),
                       ('r-open',  '{a}', '{o}', NULL,   'task', 'x', 'finished', 1, 0, 0,    500,  600,  'waiting_human'),
                       ('r-run',   '{a}', '{t}', NULL,   'task', 'x', 'running',  1, 0, 0,    1200, NULL, NULL),
                       ('r-chat',  '{a}', NULL,  '{ch}', 'chat', 'chat', 'finished', 1, 0, 0, 1300, 1400, 'success'),
                       ('r-late',  '{a}', '{t}', NULL,   'task', 'x', 'running',  1, 0, 0,    2500, NULL, NULL);
                     INSERT INTO approvals(id, task_id, agent_id, key, tool_name, input, status, created_ms, decided_by, decided_ms) VALUES
                       ('ap1', '{t}', '{a}', 'k1', 'Bash', '{{}}', 'allowed', 0, 'm', 1600),
                       ('ap2', '{t}', '{a}', 'k2', 'Bash', '{{}}', 'denied', 0, '{a}', 1650),
                       ('ap3', '{t}', '{a}', 'k3', 'Bash', '{{}}', 'denied', 0, 'm', 2100);
                     INSERT INTO plans(id, task_id, agent_id, summary, steps, status, created_ms, decided_by, decided_ms) VALUES
                       ('pl1', '{t}', '{a}', 's', '[]', 'rejected', 0, 'm', 1700);
                     INSERT INTO comments(id, task_id, author_kind, author_id, body, created_ms) VALUES
                       ('c1', '{t}', 'human', 'm', '30 days', 1799),
                       ('c2', '{o}', 'human', 'm', 'older', 300);
                     -- q2's only comment is older than the question: nobody answered it.
                     INSERT INTO inbox(id, kind, task_id, run_id, message, created_ms, updated_ms, resolved_ms) VALUES
                       ('q1', 'question', '{t}', 'r-ask', '?', 400, 400, 1800),
                       ('q2', 'question', '{o}', 'r-open', '?', 600, 600, 1900),
                       ('q3', 'question', '{q}', NULL, '?', 1550, 1550, NULL),
                       ('q4', 'question', '{e}', NULL, '?', 500, 500, NULL);
                     INSERT INTO gate_requests(id, gate, gate_id, task_id, agent_id, action, detail, state, decidable, created_ms) VALUES
                       ('g1', 'hub', 'x1', '{t}', '{a}', 'deploy', '', 'denied', 1, 0);
                     -- An agent's audit row is no person's decision.
                     INSERT INTO audit(ts_ms, actor_kind, actor_id, action, target, detail) VALUES
                       (1810, 'human', 'm', 'gate.decide', 'g1', '{{\"approve\":false}}'),
                       (1820, 'human', 'm', 'task.release', '{t}', '{{\"approve\":true}}'),
                       (1830, 'agent', '{a}', 'task.release', '{t}', '{{\"approve\":true}}');"
                ))?;
                Ok(())
            })
            .await
            .unwrap();
        let (s, v) = call(&app, "GET", "/timeline?from=1000&to=2000", json!(null)).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let runs: Vec<(&str, &str, serde_json::Value)> = v["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["run_id"].as_str().unwrap(),
                    r["status"].as_str().unwrap(),
                    r["wait_end_ms"].clone(),
                )
            })
            .collect();
        // r-ask waited until its answer woke r-woke; r-open still waits (its task stays blocked).
        assert_eq!(
            runs,
            [
                ("r-ask", "finished", json!(1500)),
                ("r-open", "finished", json!(null)),
                ("r-span", "finished", json!(null)),
                ("r-run", "running", json!(null)),
                ("r-chat", "finished", json!(null)),
            ]
        );
        assert_eq!(v["runs"][4]["chat_id"], json!(chat));
        // The agent's own decision and the one after `to` are left out.
        assert_eq!(
            v["decisions"],
            json!([
                {"user_id": "m", "ts_ms": 500, "kind": "question", "ok": null, "task_id": early},
                {"user_id": "m", "ts_ms": 1550, "kind": "question", "ok": null, "task_id": asked},
                {"user_id": "m", "ts_ms": 1600, "kind": "approval", "ok": true, "task_id": task},
                {"user_id": "m", "ts_ms": 1700, "kind": "plan", "ok": false, "task_id": task},
                {"user_id": "m", "ts_ms": 1800, "kind": "answer", "ok": null, "task_id": task},
                {"user_id": "m", "ts_ms": 1810, "kind": "gate", "ok": false, "task_id": task},
                {"user_id": "m", "ts_ms": 1820, "kind": "review", "ok": true, "task_id": task},
            ])
        );
        // Another member sees that the agent chatted, not with whom.
        let (_, v) = call_as(
            &app,
            Some(("m", false)),
            "GET",
            "/timeline?from=1000&to=2000",
            json!(null),
        )
        .await;
        assert_eq!(
            (&v["runs"][4]["run_id"], &v["runs"][4]["chat_id"]),
            (&json!(null), &json!(null))
        );
        assert_eq!(v["decisions"].as_array().unwrap().len(), 7);
        for bad in ["from=2000&to=1000", "from=0&to=3000000000"] {
            let (s, _) = call(&app, "GET", &format!("/timeline?{bad}"), json!(null)).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[tokio::test]
    async fn queue_lists_queued_runs_in_start_order_and_hides_runs_the_reader_may_not_see() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let agent = agent_id(&app, "a").await;
        let chat = call(&app, "POST", "/chats", json!({"agent_id": agent})).await.1["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (a, ch) = (agent.clone(), chat.clone());
        st.sched
            .db()
            .call(move |c| {
                // The chat run waits in backoff, so it comes after the one that may start now.
                c.execute(
                    "INSERT INTO runs(id, agent_id, kind, trigger, status, attempt, not_before_ms, created_ms, chat_id)
                     VALUES('r-later', ?1, 'chat', 'chat', 'queued', 2, 900, 1, ?2),
                           ('r-done', ?1, 'chat', 'chat', 'finished', 1, 0, 0, ?2),
                           ('r-next', ?1, 'chat', 'chat', 'queued', 1, 0, 7, ?2)",
                    params![a, ch],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let (s, v) = call(&app, "GET", "/queue", json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        let row = |id: &str, nb: i64, cr: i64| json!({"agent_id": agent, "kind": "chat", "trigger": "chat", "created_ms": cr, "not_before_ms": nb, "run_id": id, "task_id": null});
        assert_eq!(v, json!([row("r-next", 0, 7), row("r-later", 900, 1)]));
        // Another member sees the queue, not whose chat it is.
        let (_, v) = call_as(&app, Some(("m", false)), "GET", "/queue", json!(null)).await;
        assert_eq!(v[0]["run_id"], json!(null));
        assert_eq!(v.as_array().unwrap().len(), 2);
    }

    /// The table the org model spec (§6) asks for. A GET route that is missing here fails it.
    #[tokio::test]
    async fn every_read_route_asks_visible() {
        let src = include_str!("api.rs");
        let src = &src[src.find("pub fn router(").unwrap()..];
        let routed: Vec<&str> = src[..src.find(".route_layer(").unwrap()]
            .split(".route(")
            .skip(1)
            .filter(|r| [" get(", ".get(", "::get("].iter().any(|g| r.contains(g)))
            .map(|r| r.split('"').nth(1).unwrap())
            .collect();
        let listed: Vec<&str> = READS.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            routed, listed,
            "every GET route of the router has a row in READS, in order"
        );

        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let agent = agent_id(&app, "a").await;
        let id = |v: (StatusCode, serde_json::Value)| v.1["id"].as_str().unwrap().to_owned();
        let project = id(call(&app, "POST", "/projects", json!({"name": "infra"})).await);
        let task = id(call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "t", "assignee_agent_id": agent}),
        )
        .await);
        let doc = id(call(&app, "POST", "/documents", json!({"title": "Handbook"})).await);
        let chat = id(call(&app, "POST", "/chats", json!({"agent_id": agent})).await);
        let note = id(call(&app, "POST", "/notes", json!({"body": "idea"})).await);
        let run = call(&app, "GET", &format!("/tasks/{task}/runs"), json!(null)).await.1[0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        for (route, stranger) in READS {
            let own = match route.split('/').nth(1).unwrap() {
                "projects" => &project,
                "agents" => &agent,
                "tasks" => &task,
                "documents" => &doc,
                "chats" => &chat,
                "notes" => &note,
                "runs" => &run,
                _ => "x",
            };
            let path = route
                .replace("{id}", own)
                .replace("{rev}", "1")
                .replace("{file}", "notes.md")
                .replace("{*path}", "a.txt");
            // The template source's file route takes its path as a query.
            let path = if path.ends_with("/file") {
                format!("{path}?path=a.md")
            } else {
                path
            };
            let seeded = if UNSEEDED.contains(route) { 404 } else { 200 };
            assert_eq!(call(&app, "GET", &path, json!(null)).await.0, seeded, "admin, {route}");
            let s = call_as(&app, Some(("stranger", false)), "GET", &path, json!(null))
                .await
                .0;
            assert_eq!(s, *stranger, "stranger, {route}");
        }

        // A chat's run is the chat: the admin's is not for another member, whatever the route.
        let (a, ch) = (agent.clone(), chat.clone());
        st.sched
            .db()
            .call(move |c| {
                c.execute(
                    "INSERT INTO runs(id, agent_id, kind, trigger, status, attempt, not_before_ms, created_ms, chat_id)
                     VALUES('r-chat', ?1, 'chat', 'chat', 'finished', 1, 0, 0, ?2)",
                    params![a, ch],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        for path in [
            format!("/chats/{chat}"),
            "/runs/r-chat".into(),
            "/runs/r-chat/events".into(),
        ] {
            assert_eq!(call(&app, "GET", &path, json!(null)).await.0, StatusCode::OK, "{path}");
            let s = call_as(&app, Some(("m", false)), "GET", &path, json!(null)).await.0;
            assert_eq!(s, StatusCode::NOT_FOUND, "member, {path}");
        }
    }

    #[tokio::test]
    async fn member_can_create_task_but_not_agent() {
        let (app, _st, _d) = app();
        member(&app, "m", "member").await;
        assert_eq!(
            call_as(&app, Some(("m", false)), "POST", "/tasks", json!({"title": "t"}))
                .await
                .0,
            StatusCode::CREATED
        );
        assert_eq!(
            call_as(
                &app,
                Some(("m", false)),
                "POST",
                "/agents",
                json!({"name":"x","model":"m","prompt":"p"})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_as(&app, Some(("m", false)), "GET", "/audit", json!(null)).await.0,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn project_right_overrides_company_role() {
        let (app, _st, _d) = app();
        member(&app, "v", "member").await;
        member(&app, "m", "member").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/v"),
            json!({"right": "write"}),
        )
        .await;
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/m"),
            json!({"right": "read"}),
        )
        .await;
        let in_project = json!({"title": "t", "project_id": pid});
        assert_eq!(
            call_as(&app, Some(("v", false)), "POST", "/tasks", in_project.clone())
                .await
                .0,
            StatusCode::CREATED
        );
        assert_eq!(
            call_as(&app, Some(("m", false)), "POST", "/tasks", in_project).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_as(&app, Some(("m", false)), "POST", "/tasks", json!({"title": "t"}))
                .await
                .0,
            StatusCode::CREATED
        );
    }

    #[tokio::test]
    async fn tasks_can_be_unassigned_and_lose_their_due_date() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let (s, t) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "t", "assignee_agent_id": "", "assignee_user_id": "m", "due_ms": 5}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "an empty agent is no agent: {t}");
        let tid = t["id"].as_str().unwrap().to_owned();
        // The same date again keeps the reminders already sent; a new date gets them again.
        let reminded = |tid: String| {
            let st = st.clone();
            async move {
                st.sched
                    .db()
                    .call(move |c| {
                        Ok(
                            c.query_row("SELECT reminded_before FROM tasks WHERE id=?1", [tid], |r| {
                                r.get::<_, bool>(0)
                            })?,
                        )
                    })
                    .await
                    .unwrap()
            }
        };
        let t2 = tid.clone();
        st.sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE tasks SET reminded_before=1 WHERE id=?1", [t2])?))
            .await
            .unwrap();
        call(&app, "PATCH", &format!("/tasks/{tid}"), json!({"due_ms": 5})).await;
        assert!(reminded(tid.clone()).await);
        call(&app, "PATCH", &format!("/tasks/{tid}"), json!({"due_ms": 6})).await;
        assert!(!reminded(tid.clone()).await);
        let (s, t) = call(
            &app,
            "PATCH",
            &format!("/tasks/{tid}"),
            json!({"assignee_agent_id": "", "due_ms": 0}),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{t}");
        assert_eq!(
            (
                t["assignee_agent_id"].clone(),
                t["assignee_user_id"].clone(),
                t["due_ms"].clone()
            ),
            (json!(null), json!(null), json!(null))
        );
    }

    #[tokio::test]
    async fn a_person_assignee_needs_write_access_to_the_project() {
        let (app, _st, _d) = app();
        member(&app, "v", "member").await;
        member(&app, "m", "member").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/m"),
            json!({"right": "read"}),
        )
        .await;
        let (s, t) = call(&app, "POST", "/tasks", json!({"title": "t", "assignee_user_id": "m"})).await;
        assert_eq!(s, StatusCode::CREATED);
        let tid = t["id"].as_str().unwrap().to_owned();
        let (s, _) = call(&app, "PATCH", &format!("/tasks/{tid}"), json!({"project_id": pid})).await;
        assert_eq!(
            s,
            StatusCode::BAD_REQUEST,
            "moving the task where its person only reads"
        );
        let (s, _) = call(
            &app,
            "PATCH",
            &format!("/tasks/{tid}"),
            json!({"project_id": pid, "assignee_user_id": ""}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "an empty person does not skip the check");
        let (s, _) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "t", "project_id": pid, "assignee_user_id": "m"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/v"),
            json!({"right": "write"}),
        )
        .await;
        let (s, _) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "t", "project_id": pid, "assignee_user_id": "v"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "a write right lets v work in the project");
        let (_, rights) = call(&app, "GET", &format!("/projects/{pid}/rights"), json!(null)).await;
        assert_eq!(
            rights,
            json!([{"user_id": "m", "right": "read"}, {"user_id": "v", "right": "write"}])
        );
        let open_flags = |inbox: &serde_json::Value| {
            inbox
                .as_array()
                .unwrap()
                .iter()
                .filter(|i| i["kind"] == "assignee_without_rights")
                .count()
        };
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/v"),
            json!({"right": "read"}),
        )
        .await;
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/v"),
            json!({"right": "read"}),
        )
        .await;
        let (_, inbox) = call(&app, "GET", "/inbox", json!(null)).await;
        assert_eq!(open_flags(&inbox), 1, "the stranded task is flagged once: {inbox}");
        member(&app, "a", "admin").await;
        let (s, _) = call(
            &app,
            "PATCH",
            &format!("/tasks/{tid}"),
            json!({"assignee_user_id": "a"}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (_, inbox) = call(&app, "GET", "/inbox", json!(null)).await;
        assert_eq!(open_flags(&inbox), 1, "reassigning resolves the flag: {inbox}");
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/v"),
            json!({"right": "write"}),
        )
        .await;
        let (_, inbox) = call(&app, "GET", "/inbox", json!(null)).await;
        assert_eq!(open_flags(&inbox), 0, "restored rights resolve the flag: {inbox}");
    }

    #[tokio::test]
    async fn documents_with_revisions_comments_and_attachments() {
        let (app, _st, _d) = app();
        member(&app, "m", "member").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/m"),
            json!({"right": "read"}),
        )
        .await;
        let m = Some(("m", false));
        // Read-only on the project: no new pages there, but company-wide pages are fine.
        let (s, _) = call_as(
            &app,
            m,
            "POST",
            "/documents",
            json!({"title": "Infra", "project_id": pid}),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, d) = call_as(
            &app,
            m,
            "POST",
            "/documents",
            json!({"title": "Handbook", "body": "Be kind."}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let id = d["id"].as_str().unwrap().to_owned();
        let doc = format!("/documents/{id}");
        let (s, d) = call(
            &app,
            "PUT",
            &doc,
            json!({"body": "Be kind. Ship small.", "base_revision": 1}),
        )
        .await;
        assert_eq!((s, d["revision"].as_i64()), (StatusCode::OK, Some(2)));
        // A second editor still on revision 1 gets a conflict instead of overwriting.
        let (s, _) = call_as(&app, m, "PUT", &doc, json!({"body": "Be rude.", "base_revision": 1})).await;
        assert_eq!(s, StatusCode::CONFLICT);
        let (s, old) = call(&app, "GET", &format!("{doc}/revisions/1"), json!(null)).await;
        assert_eq!((s, old["body"].as_str()), (StatusCode::OK, Some("Be kind.")));
        let (s, _) = call_as(
            &app,
            m,
            "POST",
            &format!("{doc}/comments"),
            json!({"quote": "Ship small", "body": "How small?"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "t"})).await;
        let tid = t["id"].as_str().unwrap().to_owned();
        let (s, _) = call(
            &app,
            "POST",
            &format!("/tasks/{tid}/documents"),
            json!({"document_id": id}),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (_, t) = call(&app, "GET", &format!("/tasks/{tid}"), json!(null)).await;
        assert_eq!(t["documents"][0]["title"], "Handbook");
        let (_, full) = call(&app, "GET", &doc, json!(null)).await;
        assert_eq!(full["comments"][0]["quote"], "Ship small");
        assert_eq!(full["tasks"][0]["id"], tid.as_str());
        let (_, hits) = call(&app, "GET", "/documents?q=small", json!(null)).await;
        assert_eq!(hits.as_array().unwrap().len(), 1);
        // Switched off: no more edits.
        call(&app, "PUT", "/settings/documents", json!({"value": "off"})).await;
        let (s, _) = call(&app, "PUT", &doc, json!({"body": "x", "base_revision": 2})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn search_groups_hits_by_kind_for_members_only() {
        let (app, _st, _d) = app();
        member(&app, "m", "member").await;
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "Renew the TLS certificate"})).await;
        let tid = t["id"].as_str().unwrap();
        call(
            &app,
            "POST",
            &format!("/tasks/{tid}/comments"),
            json!({"body": "certbot failed"}),
        )
        .await;
        call(
            &app,
            "POST",
            "/documents",
            json!({"title": "Certificates", "body": "where they live"}),
        )
        .await;
        let (s, h) = call_as(&app, Some(("m", false)), "GET", "/search?q=cert", json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h["tasks"][0]["id"], tid);
        assert_eq!(h["comments"][0]["task_id"], tid);
        assert_eq!(h["comments"][0]["title"], "Renew the TLS certificate");
        assert_eq!(h["documents"][0]["title"], "Certificates");
        assert_eq!(h["results"], json!([]));
        let (s, h) = call_as(&app, Some(("m", false)), "GET", "/search?q=%22%20NOT%20*", json!(null)).await;
        assert_eq!((s, &h["tasks"]), (StatusCode::OK, &json!([])), "syntax is never a 500");
        let (s, h) = call_as(&app, Some(("stranger", false)), "GET", "/search?q=cert", json!(null)).await;
        assert_eq!(
            s,
            StatusCode::NOT_FOUND,
            "a stranger finds nothing, not even empty groups: {h}"
        );
    }

    #[tokio::test]
    async fn artifacts_are_listed_and_served_safely() {
        let (app, st, _d) = app();
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "t"})).await;
        let tid = t["id"].as_str().unwrap().to_owned();
        let results = st.sched.layout().task_dir(&tid).join("results");
        std::fs::create_dir_all(&results).unwrap();
        std::fs::write(results.join("report.md"), "# Done").unwrap();
        std::fs::write(results.join("page.html"), "<script>alert(1)</script>").unwrap();
        std::os::unix::fs::symlink(_d.path().join("secret.key"), results.join("key.md")).unwrap();
        let (s, list) = call(&app, "GET", &format!("/tasks/{tid}/artifacts"), json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        let names: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["page.html", "report.md"]);
        let get = |path: &str| {
            Request::builder()
                .uri(format!("/tasks/{tid}/artifacts/{path}"))
                .header("x-hyperhq-front", FRONT)
                .header("x-hyperhq-user-id", ADMIN)
                .header("x-hyperhq-user-name", ADMIN)
                .header("x-hyperhq-instance-admin", "1")
                .body(Body::empty())
                .unwrap()
        };
        let r = app.clone().oneshot(get("report.md")).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()["content-type"], "text/plain; charset=utf-8");
        assert!(
            r.headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .starts_with("sandbox")
        );
        let r = app.clone().oneshot(get("page.html")).await.unwrap();
        assert!(
            r.headers()["content-disposition"]
                .to_str()
                .unwrap()
                .starts_with("attachment")
        );
        assert_eq!(r.headers()["content-type"], "application/octet-stream");
        for bad in ["key.md", "..%2Fsecret.key"] {
            assert_eq!(
                app.clone().oneshot(get(bad)).await.unwrap().status(),
                StatusCode::NOT_FOUND,
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn permission_mode_bypass_is_refused_for_personal_agents() {
        let (app, _st, d) = app();
        let body = "---\nname: reviewer\nmodel: m\npermission_mode: bypass\n---\nReview.";
        let (src, commit) = crate::worker::templates::tests::sample_repo(d.path(), body);
        let (s, source) = call(
            &app,
            "POST",
            "/templates/sources",
            json!({"name": "cat", "url": src.to_str().unwrap(), "commit": commit}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{source}");
        let from =
            |personal: bool| json!({"source_id": source["id"], "path": "reviewer/AGENT.md", "personal": personal});
        let (s, e) = call(&app, "POST", "/agents/from-template", from(true)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
        assert!(e.to_string().contains("a personal agent cannot run in bypass"), "{e}");
        // A company agent may: only agent managers create one.
        let (s, a) = call(&app, "POST", "/agents/from-template", from(false)).await;
        assert_eq!(s, StatusCode::CREATED, "{a}");
        assert_eq!(a["config"]["permission_mode"], "bypass");
    }

    #[tokio::test]
    async fn templates_and_personal_agents() {
        let (app, st, d) = app();
        let body =
            "---\nname: reviewer\ndescription: checks work\nmodel: m\nbudget: {monthly_tokens: 99000000}\n---\nReview.";
        let (src, first) = crate::worker::templates::tests::sample_repo(d.path(), body);
        let (_, second) =
            crate::worker::templates::tests::sample_repo(d.path(), &body.replace("Review.", "Review twice."));
        let url = src.to_str().unwrap();
        let (s, _) = call(
            &app,
            "POST",
            "/templates/sources",
            json!({"name": "cat", "url": url, "commit": "main"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "a branch is not a pin");
        let (s, source) = call(
            &app,
            "POST",
            "/templates/sources",
            json!({"name": "cat", "url": url, "commit": first}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{source}");
        let sid = source["id"].as_str().unwrap().to_owned();
        let (_, list) = call(&app, "GET", "/templates", json!(null)).await;
        assert_eq!(
            (list[0]["path"].as_str(), list[0]["name"].as_str()),
            (Some("reviewer/AGENT.md"), Some("reviewer"))
        );
        // Updating shows the diff first and changes nothing until pinned.
        let (_, pre) = call(
            &app,
            "POST",
            &format!("/templates/sources/{sid}/preview"),
            json!({"commit": second}),
        )
        .await;
        assert!(pre["diff"].as_str().unwrap().contains("+Review twice."), "{pre}");
        let (s, _) = call(
            &app,
            "PUT",
            &format!("/templates/sources/{sid}"),
            json!({"commit": second}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        // A company agent from the template.
        let (s, a) = call(
            &app,
            "POST",
            "/agents/from-template",
            json!({"source_id": sid, "path": "reviewer/AGENT.md", "name": "rev-1"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{a}");
        assert!(a["prompt"].as_str().unwrap().contains("twice") && a["owner_user_id"].is_null());
        // Personal agents: switched on, the template approved, budget capped, one per person here.
        member(&app, "m", "member").await;
        member(&app, "o", "member").await;
        let m = Some(("m", false));
        let personal = json!({"source_id": sid, "path": "reviewer/AGENT.md", "name": "m-rev", "personal": true});
        assert_eq!(
            call_as(&app, m, "POST", "/agents/from-template", personal.clone())
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        call(&app, "PUT", "/settings/personal_agents", json!({"value": "on"})).await;
        call(
            &app,
            "PUT",
            "/settings/personal_agents_per_person",
            json!({"value": "1"}),
        )
        .await;
        assert_eq!(
            call_as(&app, m, "POST", "/agents/from-template", personal.clone())
                .await
                .0,
            StatusCode::BAD_REQUEST,
            "not approved"
        );
        call(
            &app,
            "PUT",
            &format!("/templates/sources/{sid}/personal"),
            json!({"path": "reviewer/AGENT.md", "personal": true}),
        )
        .await;
        let (s, pa) = call_as(&app, m, "POST", "/agents/from-template", personal.clone()).await;
        assert_eq!(s, StatusCode::CREATED, "{pa}");
        assert_eq!(pa["owner_user_id"], "m");
        let pid = pa["id"].as_str().unwrap().to_owned();
        let p2 = pid.clone();
        let doc = st
            .sched
            .db()
            .call(move |c| crate::worker::agents::doc_of(c, &p2))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            doc.front.budget.unwrap().monthly_tokens,
            Some(2_000_000),
            "capped by the company limit"
        );
        let again = json!({"source_id": sid, "path": "reviewer/AGENT.md", "name": "m-rev-2", "personal": true});
        assert_eq!(
            call_as(&app, m, "POST", "/agents/from-template", again).await.0,
            StatusCode::BAD_REQUEST,
            "limit"
        );
        // Only its person gives it work.
        let task = json!({"title": "t", "assignee_agent_id": pid});
        assert_eq!(
            call_as(&app, Some(("o", false)), "POST", "/tasks", task.clone())
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(call_as(&app, m, "POST", "/tasks", task).await.0, StatusCode::CREATED);
        // Its chats stay with its person; others cannot read or drive them.
        let o = Some(("o", false));
        let (s, chat) = call_as(&app, m, "POST", "/chats", json!({"agent_id": pid})).await;
        assert_eq!(s, StatusCode::CREATED);
        let cid = chat["id"].as_str().unwrap();
        assert_eq!(
            call_as(&app, o, "POST", "/chats", json!({"agent_id": pid})).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_as(&app, o, "GET", &format!("/chats/{cid}"), json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        let msg = json!({"body": "hi"});
        assert_eq!(
            call_as(&app, o, "POST", &format!("/chats/{cid}/messages"), msg).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(call_as(&app, o, "GET", "/chats", json!(null)).await.1, json!([]));
        // A chat becomes one task; a second click does not make another.
        let turn = format!("/chats/{cid}/task");
        let (one, two) = tokio::join!(
            call_as(&app, m, "POST", &turn, json!(null)),
            call_as(&app, m, "POST", &turn, json!(null))
        );
        let mut got = [one.0, two.0];
        got.sort();
        assert_eq!(
            got,
            [StatusCode::CREATED, StatusCode::CONFLICT],
            "even at the same moment"
        );
        // Naming it in a comment does not wake it for someone else.
        let (_, t) = call_as(&app, o, "POST", "/tasks", json!({"title": "x"})).await;
        let tid = t["id"].as_str().unwrap().to_owned();
        call_as(
            &app,
            o,
            "POST",
            &format!("/tasks/{tid}/comments"),
            json!({"body": "@m-rev look"}),
        )
        .await;
        let runs = st
            .sched
            .db()
            .call(move |c| crate::worker::store::runs_for_task(c, &tid))
            .await
            .unwrap();
        assert!(runs.is_empty());
        assert_eq!(
            call(&app, "PUT", "/settings/review_gate", json!({"value": "agent:m-rev"}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(
                &app,
                "PUT",
                "/settings/review_gate",
                json!({"value": "agent:m-rev+human"})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        // Its mail drafts are its person's to send.
        let (_, t) = call_as(&app, m, "POST", "/tasks", json!({"title": "mine"})).await;
        let (p3, t3) = (pid.clone(), t["id"].as_str().unwrap().to_owned());
        let draft = st
            .sched
            .db()
            .call(move |c| crate::worker::mail::draft(c, &t3, &p3, &["x@example.org".into()], "s", "b"))
            .await
            .unwrap();
        let decide = format!("/mails/{}/decide", draft.id);
        assert_eq!(
            call_as(&app, o, "POST", &decide, json!({"send": false})).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_as(&app, m, "POST", &decide, json!({"send": false})).await.0,
            StatusCode::OK
        );
        // When its person leaves, the personal agent stops and the admins hear of the open tasks.
        assert_eq!(
            call(&app, "DELETE", "/members/m", json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
        let (_, agent) = call(&app, "GET", &format!("/agents/{pid}"), json!(null)).await;
        assert_eq!(agent["paused"], true);
        let (_, inbox) = call(&app, "GET", "/inbox", json!(null)).await;
        assert!(
            inbox.as_array().unwrap().iter().any(|i| i["kind"] == "member_left"),
            "{inbox}"
        );
    }

    #[tokio::test]
    async fn grants_are_admin_only() {
        let (app, _st, _d) = app();
        member(&app, "m", "member").await;
        let m = Some(("m", false));
        call(&app, "PUT", "/secrets/github:token", json!({"value": "ghp"})).await;
        let uri = "/grants/department/general/secret/github:token";
        assert_eq!(call_as(&app, m, "PUT", uri, json!(null)).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(&app, "PUT", uri, json!(null)).await.0, StatusCode::NO_CONTENT);
        assert_eq!(
            call(&app, "PUT", "/grants/department/general/secret/nope", json!(null))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        // Everyone sees what a department may use.
        let (_, list) = call_as(&app, m, "GET", "/grants", json!(null)).await;
        assert_eq!(
            list,
            json!([{"scope": "department", "scope_id": "general", "kind": "secret", "name": "github:token"}])
        );
        assert_eq!(
            call_as(&app, m, "DELETE", uri, json!(null)).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(call(&app, "DELETE", uri, json!(null)).await.0, StatusCode::NO_CONTENT);
        assert_eq!(call(&app, "DELETE", uri, json!(null)).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn only_an_admins_list_change_grants_a_secret_to_the_agent() {
        let (app, st, _d) = app();
        for s in ["A", "B", "MAIL_FROM"] {
            call(&app, "PUT", &format!("/secrets/{s}"), json!({"value": "v"})).await;
        }
        let md = |secrets: &str| format!("---\nname: ops\nmodel: m\nsecrets: [{secrets}]\n---\np");
        // Names that cannot be granted are skipped; the save succeeds.
        let (s, a) = call(
            &app,
            "POST",
            "/agents/import",
            json!({"agent_md": md("A, MAIL_FROM, nope")}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{a}");
        let id = a["id"].as_str().unwrap().to_owned();
        let granted = || async {
            let (_, list) = call(&app, "GET", "/grants", json!(null)).await;
            list.as_array()
                .unwrap()
                .iter()
                .map(|g| {
                    assert_eq!((&g["scope"], &g["scope_id"]), (&json!("agent"), &json!(id)));
                    g["name"].as_str().unwrap().to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(granted().await, ["A"]);

        // The agent's own change grants nothing, and neither does a later unrelated save.
        let (aid, own) = (id.clone(), md("A, B"));
        st.sched
            .db()
            .call(move |c| {
                let doc = agents::parse(&own).map_err(|e| anyhow::anyhow!(e))?;
                let who = audit::Who {
                    kind: "agent",
                    id: &aid,
                };
                agents::save(c, Some(&aid), &doc, who).map_err(|e| anyhow::anyhow!("{e:?}"))?;
                Ok(())
            })
            .await
            .unwrap();
        let uri = format!("/agents/{id}/agent.md");
        let (s, _) = call(&app, "PUT", &uri, json!({"agent_md": md("A, B") + " more"})).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(granted().await, ["A"]);

        // Removing a name takes its grant; adding it back (here: by restoring) grants it again.
        call(&app, "PUT", &uri, json!({"agent_md": md("B")})).await;
        assert!(granted().await.is_empty());
        let (s, _) = call(&app, "POST", &format!("/agents/{id}/revisions/1/restore"), json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(granted().await, ["A"]);

        // Removing the grant takes the name off the list, as a new revision.
        let revisions = || async {
            let (_, revs) = call(&app, "GET", &format!("/agents/{id}/revisions"), json!(null)).await;
            revs.as_array().unwrap().len()
        };
        let before = revisions().await;
        let grant = format!("/grants/agent/{id}/secret/A");
        assert_eq!(
            call(&app, "DELETE", &grant, json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(revisions().await, before + 1);
        let (_, doc) = call(&app, "GET", &format!("/agents/{id}/doc"), json!(null)).await;
        assert_eq!(doc["front"]["secrets"], json!(["MAIL_FROM", "nope"]));

        // Approving an agent's proposal is an admin's save too.
        let (aid, body) = (id.clone(), md("MAIL_FROM, nope, B"));
        st.sched
            .db()
            .call(move |c| {
                c.execute(
                    "INSERT INTO proposals(id, agent_id, target_agent_id, body, reason, status, created_ms, base_rev)
                     VALUES('pr', ?1, ?1, ?2, 'r', 'pending', 0,
                            (SELECT MAX(rev) FROM agent_revisions WHERE agent_id=?1))",
                    [&aid, &body],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let (s, b) = call(
            &app,
            "POST",
            "/proposals/pr/decide",
            json!({"apply": true, "grants": ["B"]}),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT, "{b}");
        assert_eq!(granted().await, ["B"]);
    }

    #[tokio::test]
    async fn connectors_are_admin_only_and_hide_their_setup() {
        let (app, _st, _d) = app();
        member(&app, "m", "member").await;
        let gh = json!({"name": "github", "kind": "stdio", "command": "/usr/local/bin/gh-mcp",
                        "env": {"GITHUB_TOKEN": "secret:GITHUB_TOKEN"}});
        let m = Some(("m", false));
        assert_eq!(
            call_as(&app, m, "PUT", "/connectors/github", gh.clone()).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(&app, "PUT", "/connectors/github", gh.clone()).await.0,
            StatusCode::NO_CONTENT
        );
        let bad = json!({"name": "x", "kind": "stdio", "command": "relative"});
        assert_eq!(call(&app, "PUT", "/connectors/x", bad).await.0, StatusCode::BAD_REQUEST);
        let again = call(&app, "PUT", "/connectors/github?create=true", gh.clone()).await.0;
        assert_eq!(again, StatusCode::CONFLICT, "a new connector never replaces one");
        let (_, list) = call_as(&app, m, "GET", "/connectors", json!(null)).await;
        assert_eq!(list, json!([{"name": "github", "kind": "stdio"}]));
        let (_, list) = call(&app, "GET", "/connectors", json!(null)).await;
        assert_eq!(list[0]["env"]["GITHUB_TOKEN"], "secret:GITHUB_TOKEN");
        assert_eq!(
            call(&app, "DELETE", "/connectors/github", json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
    }

    /// A request with only an `authorization` header, as the front forwards a runner's.
    async fn call_auth(
        app: &Router,
        auth: &str,
        method: &str,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("authorization", auth)
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    #[tokio::test]
    async fn runners_admin_only_and_audited() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let m = Some(("m", false));
        let mac = json!({"name": "mac", "labels": ["xcode"]});
        assert_eq!(
            call_as(&app, m, "POST", "/runners", mac.clone()).await.0,
            StatusCode::FORBIDDEN
        );
        let (s, b) = call(&app, "POST", "/runners", mac.clone()).await;
        assert_eq!(s, StatusCode::CREATED, "{b}");
        assert!(b["code"].as_str().unwrap().starts_with("ghq_rp_lab_"), "{b}");
        assert_eq!(
            call(&app, "POST", "/runners", mac.clone()).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            call(&app, "POST", "/runners", json!({"name": "Bad"})).await.0,
            StatusCode::BAD_REQUEST
        );
        let (_, list) = call_as(&app, m, "GET", "/runners", json!(null)).await;
        assert_eq!(list[0]["name"], "mac");
        assert_eq!(list[0]["online"], false);
        assert!(list[0].get("code").is_none());
        assert_eq!(
            call_as(
                &app,
                m,
                "PATCH",
                "/runners/mac",
                json!({"labels": ["xcode"], "paused": true})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(
                &app,
                "PATCH",
                "/runners/mac",
                json!({"labels": ["xcode"], "paused": true})
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(call(&app, "GET", "/runners", json!(null)).await.1[0]["paused"], true);
        assert_eq!(
            call(&app, "PATCH", "/runners/mac", json!({"paused": false})).await.0,
            StatusCode::NO_CONTENT
        );
        let r = call(&app, "GET", "/runners", json!(null)).await.1[0].clone();
        assert_eq!(
            (r["paused"].clone(), r["labels"].clone()),
            (json!(false), json!(["xcode"])),
            "fields left out stay"
        );
        let (s, b) = call(&app, "POST", "/runners/mac/code", json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(b["code"].as_str().unwrap().starts_with("ghq_rp_lab_"));
        assert_eq!(
            call(&app, "POST", "/runners/nope/code", json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "DELETE", "/runners/mac", json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&app, "DELETE", "/runners/mac", json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        let actions: Vec<String> = st
            .sched
            .db()
            .call(|c| {
                let mut q = c.prepare("SELECT action FROM audit WHERE action LIKE 'runner.%' ORDER BY rowid")?;
                Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(
            actions,
            [
                "runner.create",
                "runner.set",
                "runner.set",
                "runner.code",
                "runner.delete"
            ]
        );
    }

    #[tokio::test]
    async fn only_admins_change_agents_may_sudo() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        call(&app, "POST", "/runners", json!({"name": "mac", "max_runs": 3})).await;
        let sudo = async || {
            let (_, list) = call(&app, "GET", "/runners", json!(null)).await;
            (list[0]["sudo"].clone(), list[0]["max_runs"].clone())
        };
        assert_eq!(
            sudo().await,
            (json!(false), json!(3)),
            "off unless an admin turns it on"
        );
        let on = json!({"sudo": true});
        let s = call_as(&app, Some(("m", false)), "PATCH", "/runners/mac", on.clone())
            .await
            .0;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(sudo().await.0, false);
        assert_eq!(call(&app, "PATCH", "/runners/mac", on).await.0, StatusCode::NO_CONTENT);
        assert_eq!(sudo().await, (json!(true), json!(3)));
        // Another change leaves it as it is.
        call(&app, "PATCH", "/runners/mac", json!({"paused": true})).await;
        assert_eq!(sudo().await.0, true);
        let detail: String = st
            .sched
            .db()
            .call(|c| {
                Ok(c.query_row(
                    "SELECT detail FROM audit WHERE action='runner.set' ORDER BY rowid LIMIT 1",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert!(detail.contains(r#""sudo":true"#), "{detail}");
        call(&app, "PATCH", "/runners/mac", json!({"sudo": false})).await;
        assert_eq!(sudo().await, (json!(false), json!(3)));
        let (s, _) = call(&app, "POST", "/runners", json!({"name": "two", "sudo": true})).await;
        assert_eq!(s, StatusCode::CREATED);
        let (_, list) = call(&app, "GET", "/runners", json!(null)).await;
        assert_eq!(list[1]["sudo"], true);
    }

    #[tokio::test]
    async fn runner_pairs_and_polls_with_its_token_only() {
        let (app, _st, _d) = app();
        let code = call(&app, "POST", "/runners", json!({"name": "mac"})).await.1["code"]
            .as_str()
            .unwrap()
            .to_owned();
        let pair = |auth: String, pw: &'static str| {
            let app = app.clone();
            async move { call_auth(&app, &auth, "POST", "/runner/pair", json!({"password": pw})).await }
        };
        assert_eq!(pair(format!("Runner {code}"), "").await.0, StatusCode::BAD_REQUEST);
        let (s, b) = pair(format!("Runner {code}"), "pw").await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert_eq!(b["name"], "mac");
        let token = b["token"].as_str().unwrap().to_owned();
        assert_eq!(
            pair(format!("Runner {code}"), "pw").await.0,
            StatusCode::UNAUTHORIZED,
            "once"
        );
        assert_eq!(pair(format!("Runner {token}"), "pw").await.0, StatusCode::UNAUTHORIZED);

        let state = json!({"protocol": 1, "os": "macos", "vm_ip": "192.168.64.2", "home": "/Users/admin"});
        let (s, b) = call_auth(&app, &format!("Runner {token}"), "POST", "/runner/poll", state.clone()).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert_eq!(b, json!({"jobs": [], "control": []}));
        let huge = json!({"protocol": 1, "junk": "x".repeat(70_000)});
        assert_eq!(
            call_auth(&app, &format!("Runner {token}"), "POST", "/runner/poll", huge)
                .await
                .0,
            StatusCode::BAD_REQUEST,
            "the state every member can read stays small"
        );
        let (_, list) = call(&app, "GET", "/runners", json!(null)).await;
        assert_eq!(
            (list[0]["online"].clone(), list[0]["state"]["vm_ip"].clone()),
            (json!(true), json!("192.168.64.2"))
        );
        assert_eq!(
            call_auth(&app, &format!("Runner {code}"), "POST", "/runner/poll", state.clone())
                .await
                .0,
            StatusCode::UNAUTHORIZED,
            "a code is no token"
        );
        assert_eq!(
            call_auth(&app, &format!("Runner {token}"), "GET", "/tasks", json!(null))
                .await
                .0,
            StatusCode::UNAUTHORIZED,
            "a runner token is nobody on the people API"
        );
        assert_eq!(
            call(&app, "POST", "/runner/poll", state).await.0,
            StatusCode::UNAUTHORIZED,
            "a person is no runner"
        );
    }

    #[tokio::test]
    async fn the_root_token_opens_only_the_root_routes() {
        let (app, st, _d) = app();
        let (token, root) = paired_both(&app, "mac").await;
        let poll = |token: &str, uri: &'static str| {
            let (app, auth) = (app.clone(), format!("Runner {token}"));
            async move { call_auth(&app, &auth, "POST", uri, json!({"running": null})).await }
        };
        let (s, b) = poll(&root, "/runner/root/poll").await;
        assert_eq!((s, b), (StatusCode::OK, json!({"command": null, "cancel": false})));
        let online: Option<i64> = st
            .sched
            .db()
            .call(|c| Ok(c.query_row("SELECT root_last_poll_ms FROM runners", [], |r| r.get(0))?))
            .await
            .unwrap();
        assert!(online.is_some());
        assert_eq!(poll(&token, "/runner/root/poll").await.0, StatusCode::UNAUTHORIZED);
        for uri in ["/runner/poll", "/runner/jobs/r1", "/runner/runs/r1/exit"] {
            assert_eq!(poll(&root, uri).await.0, StatusCode::UNAUTHORIZED, "{uri}");
        }
        assert_eq!(
            call_auth(&app, &format!("Runner {root}"), "GET", "/tasks", json!(null))
                .await
                .0,
            StatusCode::UNAUTHORIZED,
            "nobody on the people API"
        );
        assert_eq!(
            call(&app, "POST", "/runner/root/poll", json!({})).await.0,
            StatusCode::UNAUTHORIZED,
            "a person is no helper"
        );
        let (_, list) = call(&app, "GET", "/runners", json!(null)).await;
        assert!(!list.to_string().contains("ghq_rr_"), "{list}");
    }

    /// A runner `name` that paired; returns its token.
    #[tokio::test]
    async fn a_pairing_for_a_fresh_vm_unbinds_its_tasks() {
        let (app, st, _d) = app();
        paired(&app, "mac").await;
        let task = call(&app, "POST", "/tasks", json!({"title": "t"})).await.1["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let t = task.clone();
        st.sched
            .db()
            .call(move |c| Ok(c.execute("INSERT INTO task_runners(task_id, runner) VALUES(?1, 'mac')", [t])?))
            .await
            .unwrap();
        let count = async |sql: &'static str| -> i64 {
            st.sched
                .db()
                .call(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
                .await
                .unwrap()
        };
        let pair = async |fresh: bool| {
            let code = call(&app, "POST", "/runners/mac/code", json!(null)).await.1["code"]
                .as_str()
                .unwrap()
                .to_owned();
            let body = json!({"password": "pw", "fresh_vm": fresh});
            let (s, b) = call_auth(&app, &format!("Runner {code}"), "POST", "/runner/pair", body).await;
            assert_eq!(s, StatusCode::OK, "{b}");
            b["token"].as_str().unwrap().to_owned()
        };
        // A task that was bound once and is finished has nothing to lose.
        let done = call(&app, "POST", "/tasks", json!({"title": "old"})).await.1["id"]
            .as_str()
            .unwrap()
            .to_owned();
        st.sched
            .db()
            .call(move |c| {
                c.execute("UPDATE tasks SET status='done' WHERE id=?1", [&done])?;
                Ok(c.execute("INSERT INTO task_runners(task_id, runner) VALUES(?1, 'mac')", [&done])?)
            })
            .await
            .unwrap();
        pair(false).await;
        assert_eq!(count("SELECT COUNT(*) FROM task_runners").await, 2);
        let token = pair(true).await;
        assert_eq!(count("SELECT COUNT(*) FROM task_runners").await, 0);
        assert_eq!(count("SELECT COUNT(*) FROM inbox WHERE kind='runner_reset'").await, 1);

        let (s, b) = call_auth(&app, &format!("Runner {token}"), "POST", "/runner/cli", json!(null)).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert!(b.get("version").is_some(), "{b}");
        let (s, _) = call_auth(&app, "Runner nope", "POST", "/runner/cli", json!(null)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    async fn paired(app: &Router, name: &str) -> String {
        paired_both(app, name).await.0
    }

    /// Like `paired`, also with its helper's token.
    async fn paired_both(app: &Router, name: &str) -> (String, String) {
        let code = call(app, "POST", "/runners", json!({"name": name})).await.1["code"]
            .as_str()
            .unwrap()
            .to_owned();
        let (_, b) = call_auth(
            app,
            &format!("Runner {code}"),
            "POST",
            "/runner/pair",
            json!({"password": "pw"}),
        )
        .await;
        let s = |k: &str| b[k].as_str().unwrap_or_default().to_owned();
        (s("token"), s("root_token"))
    }

    async fn call_raw(app: &Router, auth: &str, uri: &str, body: &'static str) -> StatusCode {
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("authorization", auth)
            .body(Body::from(body))
            .unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    #[tokio::test]
    async fn a_remote_process_streams_and_exits() {
        use base64ct::{Base64, Encoding};
        let (app, st, _d) = app();
        let mac = format!("Runner {}", paired(&app, "mac").await);
        let other = format!("Runner {}", paired(&app, "other").await);
        let p = st
            .sched
            .runners
            .start_remote("r1", "mac", json!({"run": "r1", "args": ["-p"]}));
        let (stop, stop_rx) = tokio::sync::watch::channel(None);
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = lines.clone();
        let t = crate::run::supervisor::Timeouts {
            silence: None,
            max_run: None,
            sigint_grace: Duration::from_millis(50),
            sigterm_grace: Duration::from_millis(50),
        };
        let run = tokio::spawn(crate::run::supervisor::supervise_process(
            p,
            b"brief".to_vec(),
            t,
            stop_rx,
            crate::run::supervisor::Input::None,
            |_| {},
            move |_, line, _| seen.lock().unwrap().push(String::from_utf8_lossy(line).into_owned()),
            |_| {},
        ));
        let (s, b) = call_auth(&app, &mac, "POST", "/runner/poll", json!({"wait_ms": 2000})).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert_eq!(b["jobs"], json!(["r1"]));
        // The job stays offered until fetched, so these polls answer at once, also while the
        // briefing is still on its way. Both it and its end must be out before the stop below.
        let mut control = b["control"].as_array().unwrap().clone();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !control.iter().any(|m| m["eof"] == true) {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let b = call_auth(&app, &mac, "POST", "/runner/poll", json!({"wait_ms": 2000}))
                    .await
                    .1;
                control.extend(b["control"].as_array().unwrap().clone());
            }
        })
        .await
        .expect("the briefing arrives");
        assert_eq!(control[0]["run"], "r1");
        assert_eq!(
            Base64::decode_vec(control[0]["input"].as_str().unwrap()).unwrap(),
            b"brief"
        );
        assert_eq!(
            call_auth(&app, &other, "POST", "/runner/jobs/r1", json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        let (s, job) = call_auth(&app, &mac, "POST", "/runner/jobs/r1", json!(null)).await;
        assert_eq!((s, job["args"].clone()), (StatusCode::OK, json!(["-p"])));
        let stream = "{\"type\":\"assistant\",\"message\":{\"content\":[]}}\n{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"ok\"}\n";
        assert_eq!(
            call_raw(&app, &other, "/runner/runs/r1/events", stream).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call_raw(&app, &mac, "/runner/runs/r1/events", stream).await,
            StatusCode::NO_CONTENT
        );
        // Signals and input reach the runner as control messages.
        stop.send(Some(StopReason::User)).unwrap();
        let (_, b) = call_auth(&app, &mac, "POST", "/runner/poll", json!({"wait_ms": 2000})).await;
        assert_eq!(b["control"][0], json!({"run": "r1", "signal": "INT"}), "{b}");
        let (s, _) = call_auth(
            &app,
            &mac,
            "POST",
            "/runner/runs/r1/exit",
            json!({"code": 0, "stderr": "bye"}),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let r = run.await.unwrap().unwrap();
        assert_eq!((r.exit_code, r.stderr_tail.as_str()), (Some(0), "bye"));
        assert!(r.result.is_some());
        assert_eq!(lines.lock().unwrap().len(), 2);
        assert_eq!(
            call_raw(&app, &mac, "/runner/runs/r1/events", stream).await,
            StatusCode::NOT_FOUND,
            "nothing after the exit"
        );
        st.sched.runners.forget("r1");
        assert_eq!(
            call_auth(&app, &mac, "POST", "/runner/jobs/r1", json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
    }

    /// A finished run of a fresh task that went to runner `runner`: (task, agent, run).
    async fn runner_run(st: &Arc<WorkerState>, runner: &str) -> (String, String, String) {
        let runner = runner.to_owned();
        st.sched
            .db()
            .call(move |c| {
                let a = store::insert_agent(c, "mac-agent", "m", "medium", "p", &AgentConfig::default())?.id;
                let t = store::insert_simple_task(c, "t", "d", Some(&a))?.id;
                let r = crate::db::new_id();
                c.execute(
                    "INSERT INTO runs(id, agent_id, task_id, kind, trigger, status, attempt, not_before_ms, created_ms, runner)
                     VALUES(?1, ?2, ?3, 'task', 'assignment', 'finished', 1, 0, 0, ?4)",
                    params![r, a, t, runner],
                )?;
                Ok((t, a, r))
            })
            .await
            .unwrap()
    }

    async fn put_bytes(app: &Router, auth: &str, uri: &str, body: &'static [u8]) -> StatusCode {
        let req = Request::builder()
            .method("PUT")
            .uri(uri)
            .header("authorization", auth)
            .body(Body::from(body))
            .unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    #[tokio::test]
    async fn results_and_memory_upload_in_parts() {
        let (app, st, _d) = app();
        let mac = format!("Runner {}", paired(&app, "mac").await);
        let (t, a, r) = runner_run(&st, "mac").await;
        let base = format!("/runner/runs/{r}/files");
        assert_eq!(
            put_bytes(&app, &mac, &format!("{base}/results/out/report.md?offset=0"), b"hello ").await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            put_bytes(&app, &mac, &format!("{base}/results/out/report.md?offset=6"), b"world").await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            put_bytes(&app, &mac, &format!("{base}/results/out/report.md?offset=3"), b"x").await,
            StatusCode::CONFLICT,
            "a part goes exactly at the end"
        );
        let file = st.sched.layout().task_dir(&t).join("results/out/report.md");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "hello world");
        assert_eq!(
            put_bytes(&app, &mac, &format!("{base}/memory/MEMORY.md?offset=0"), b"- learned").await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            std::fs::read_to_string(st.sched.agent_memory_dir(&a).join("MEMORY.md")).unwrap(),
            "- learned"
        );
        assert_eq!(
            put_bytes(&app, &mac, &format!("{base}/results/out/report.md?offset=0"), b"new").await,
            StatusCode::NO_CONTENT,
            "offset 0 starts over"
        );
    }

    #[tokio::test]
    async fn the_largest_parts_a_runner_sends_are_taken() {
        let (app, st, _d) = app();
        let mac = format!("Runner {}", paired(&app, "mac").await);
        let (t, _, r) = runner_run(&st, "mac").await;
        // The runner's PART, and a batch of events with the longest lines.
        static PART: [u8; 8 << 20] = [b'x'; 8 << 20];
        let uri = format!("/runner/runs/{r}/files/results/shot.png?offset=0");
        assert_eq!(put_bytes(&app, &mac, &uri, &PART).await, StatusCode::NO_CONTENT);
        let file = st.sched.layout().task_dir(&t).join("results/shot.png");
        assert_eq!(std::fs::metadata(file).unwrap().len(), PART.len() as u64);
        let req = Request::builder()
            .method("POST")
            .uri("/runner/runs/gone/events")
            .header("authorization", &mac)
            .body(Body::from(&PART[..]))
            .unwrap();
        let status = app.clone().oneshot(req).await.unwrap().status();
        assert_eq!(status, StatusCode::NOT_FOUND, "read, but there is no such run");
    }

    #[tokio::test]
    async fn upload_paths_are_checked() {
        let (app, st, _d) = app();
        let mac = format!("Runner {}", paired(&app, "mac").await);
        let other = format!("Runner {}", paired(&app, "other").await);
        let (t, _, r) = runner_run(&st, "mac").await;
        let base = format!("/runner/runs/{r}/files");
        for bad in [
            "results/../x",
            "results/a/../../x",
            "results/.claude/settings.json",
            "results/%2Fetc%2Fpasswd",
            "tmp/x",
            "results/",
        ] {
            let s = put_bytes(&app, &mac, &format!("{base}/{bad}?offset=0"), b"x").await;
            assert!(s == StatusCode::BAD_REQUEST || s == StatusCode::NOT_FOUND, "{bad}: {s}");
        }
        assert_eq!(
            put_bytes(&app, &other, &format!("{base}/results/x?offset=0"), b"x").await,
            StatusCode::NOT_FOUND,
            "another runner's run"
        );
        let results = st.sched.layout().task_dir(&t).join("results");
        std::fs::create_dir_all(&results).unwrap();
        let outside = _d.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, results.join("link")).unwrap();
        assert_eq!(
            put_bytes(&app, &mac, &format!("{base}/results/link/x?offset=0"), b"x").await,
            StatusCode::BAD_REQUEST,
            "never through a link"
        );
        assert!(!outside.join("x").exists());
        // Nor when `results` itself is the link.
        std::fs::remove_file(results.join("link")).unwrap();
        std::fs::remove_dir(&results).unwrap();
        std::os::unix::fs::symlink(&outside, &results).unwrap();
        assert_eq!(
            put_bytes(&app, &mac, &format!("{base}/results/y?offset=0"), b"x").await,
            StatusCode::BAD_REQUEST
        );
        assert!(!outside.join("y").exists());
    }

    #[tokio::test]
    async fn a_runner_password_is_set_only_by_pairing() {
        let (app, _st, _d) = app();
        let (s, b) = call(&app, "PUT", "/secrets/RUNNER_PASSWORD_MAC", json!({"value": "x"})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
        let (s, b) = call(&app, "DELETE", "/secrets/RUNNER_PASSWORD_MAC", json!(null)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
    }

    #[tokio::test]
    async fn hosts_crud_audited_and_admin_only() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let m = Some(("m", false));
        let mac = json!({"name": "mac", "target": "agent@mac.ts.net",
                         "host_keys": ["mac.local ssh-ed25519 AAAAC3"], "labels": ["xcode"]});
        assert_eq!(
            call_as(&app, m, "PUT", "/hosts/mac", mac.clone()).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(&app, "PUT", "/hosts/mac?create=true", mac.clone()).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&app, "PUT", "/hosts/mac?create=true", mac.clone()).await.0,
            StatusCode::CONFLICT
        );
        let (_, list) = call_as(&app, m, "GET", "/hosts", json!(null)).await;
        assert_eq!(
            (list[0]["name"].as_str(), list[0]["status"].as_str()),
            (Some("mac"), Some("unknown"))
        );
        assert!(list[0].get("target").is_none(), "members see no address: {list}");
        let (_, list) = call(&app, "GET", "/hosts", json!(null)).await;
        assert_eq!(list[0]["target"], "agent@mac.ts.net");
        assert_eq!(
            list[0]["host_keys"],
            json!(["ssh-ed25519 AAAAC3"]),
            "ssh-keyscan's host field is dropped"
        );
        assert_eq!(list[0]["in_use"], 0);
        assert_eq!(
            call(&app, "DELETE", "/hosts/mac", json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&app, "DELETE", "/hosts/mac", json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        let actions: Vec<String> = st
            .sched
            .db()
            .call(|c| {
                Ok(
                    c.prepare("SELECT action FROM audit WHERE action LIKE 'host.%' ORDER BY rowid")?
                        .query_map([], |r| r.get(0))?
                        .collect::<Result<_, _>>()?,
                )
            })
            .await
            .unwrap();
        assert_eq!(actions, ["host.set", "host.delete"]);
    }

    #[tokio::test]
    async fn host_probe_errors_and_keys_stay_with_admins() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let mac = json!({"name": "mac", "target": "agent@mac.ts.net", "host_keys": ["ssh-ed25519 AAAAC3"]});
        assert_eq!(call(&app, "PUT", "/hosts/mac", mac).await.0, StatusCode::NO_CONTENT);
        let err = "ssh: connect to host mac.ts.net port 22: Connection refused";
        st.sched.hosts_board().record("mac", false, Some(err.into()), now_ms());
        let (_, list) = call_as(&app, Some(("m", false)), "GET", "/hosts", json!(null)).await;
        assert_eq!(list[0]["status"], "down");
        assert!(
            !list.to_string().contains("mac.ts.net"),
            "members see no address: {list}"
        );
        let (_, list) = call(&app, "GET", "/hosts", json!(null)).await;
        assert_eq!(list[0]["error"], err);
        // The key is made on the server: the secrets page neither sets nor removes one.
        let set = call(&app, "PUT", "/secrets/HOST_KEY_MAC", json!({"value": "x"})).await;
        assert_eq!(set.0, StatusCode::BAD_REQUEST, "{}", set.1);
        let del = call(&app, "DELETE", "/secrets/HOST_KEY_MAC", json!(null)).await;
        assert_eq!(del.0, StatusCode::BAD_REQUEST, "{}", del.1);
    }

    #[tokio::test]
    async fn host_port_zero_is_refused() {
        let (app, _st, _d) = app();
        let mac = json!({"name": "mac", "target": "agent@mac.ts.net", "port": 0});
        assert_eq!(call(&app, "PUT", "/hosts/mac", mac).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn host_key_route_never_returns_private_key() {
        if !std::path::Path::new("/usr/bin/ssh-keygen").exists() {
            eprintln!("skipped: no ssh-keygen");
            return;
        }
        let (app, st, _d) = app();
        let (s, v) = call(&app, "POST", "/hosts/mac/key", json!({"labels": ["xcode"]})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(v["public_key"].as_str().unwrap().starts_with("ssh-ed25519 "), "{v}");
        assert!(!v.to_string().contains("PRIVATE"));
        let (_, list) = call(&app, "GET", "/hosts", json!(null)).await;
        assert_eq!(list[0]["status"], "pending");
        assert_eq!(list[0]["labels"], json!(["xcode"]));
        assert_eq!(list[0]["public_key"], v["public_key"]);
        assert!(!list.to_string().contains("PRIVATE"));
        let vault = st.sched.vault().unwrap().clone();
        let key = st
            .sched
            .db()
            .call(move |c| vault.read(c, "HOST_KEY_MAC", audit::Who::SYSTEM))
            .await
            .unwrap();
        assert!(key.unwrap().contains("OPENSSH PRIVATE KEY"));
        // Pasting the setup line keeps the generated public key.
        let done = json!({"name": "mac", "target": "agent@mac.ts.net", "host_keys": ["ssh-ed25519 AAAAC3"],
                          "labels": ["xcode"]});
        assert_eq!(call(&app, "PUT", "/hosts/mac", done).await.0, StatusCode::NO_CONTENT);
        let (_, list) = call(&app, "GET", "/hosts", json!(null)).await;
        assert_eq!(
            (list[0]["status"].as_str(), &list[0]["public_key"]),
            (Some("unknown"), &v["public_key"])
        );
    }

    #[tokio::test]
    async fn two_add_macs_at_once_make_one_host() {
        if !std::path::Path::new("/usr/bin/ssh-keygen").exists() {
            eprintln!("skipped: no ssh-keygen");
            return;
        }
        let (app, _st, _d) = app();
        // Both pass a check made before the key exists; the one transaction lets only one win.
        let body = json!({"labels": ["xcode"]});
        let (x, y) = tokio::join!(
            call(&app, "POST", "/hosts/mac/key?create=true", body.clone()),
            call(&app, "POST", "/hosts/mac/key?create=true", body.clone())
        );
        let mut got = [x.0, y.0];
        got.sort();
        assert_eq!(got, [StatusCode::OK, StatusCode::CONFLICT], "{x:?} {y:?}");
        let won = if x.0 == StatusCode::OK { x.1 } else { y.1 };
        let (_, list) = call(&app, "GET", "/hosts", json!(null)).await;
        assert_eq!(list[0]["public_key"], won["public_key"]);
    }

    #[tokio::test]
    async fn add_mac_never_rekeys_an_existing_host() {
        if !std::path::Path::new("/usr/bin/ssh-keygen").exists() {
            eprintln!("skipped: no ssh-keygen");
            return;
        }
        let (app, _st, _d) = app();
        let mac = json!({"name": "mac", "target": "agent@mac.ts.net", "host_keys": ["ssh-ed25519 AAAAC3"]});
        assert_eq!(
            call(&app, "PUT", "/hosts/mac?create=true", mac).await.0,
            StatusCode::NO_CONTENT
        );
        let (s, _) = call(&app, "POST", "/hosts/mac/key?create=true", json!({"labels": []})).await;
        assert_eq!(s, StatusCode::CONFLICT, "a second Mac under a taken name is refused");
        let (_, list) = call(&app, "GET", "/hosts", json!(null)).await;
        assert_eq!(list[0]["status"], "unknown", "the working host is untouched");
        // An explicit new key: the Mac must run the script again, so the host waits for setup.
        let (s, _) = call(&app, "POST", "/hosts/mac/key", json!({"labels": []})).await;
        assert_eq!(s, StatusCode::OK);
        let (_, list) = call(&app, "GET", "/hosts", json!(null)).await;
        assert_eq!(list[0]["status"], "pending");
    }

    #[tokio::test]
    async fn queued_run_shows_waiting_for_hosts() {
        let (app, st, _d) = app();
        let (a, t) = st
            .sched
            .db()
            .call(|c| {
                let doc = agents::parse("---\nname: ios\nmodel: m\nhosts: [xcode]\n---\njob")
                    .map_err(|e| anyhow::anyhow!(e))?;
                let a = agents::save(c, None, &doc, audit::Who::SYSTEM)
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?
                    .id;
                let t = store::insert_simple_task(c, "t", "d", Some(&a))?.id;
                Ok((a, t))
            })
            .await
            .unwrap();
        st.sched.enqueue(&a, &t, "assignment").await.unwrap();
        let (_, q) = call(&app, "GET", "/queue", json!(null)).await;
        assert_eq!(q[0]["waiting_for_hosts"], json!(["xcode"]), "{q}");
        let (_, rs) = call(&app, "GET", &format!("/tasks/{t}/runs"), json!(null)).await;
        assert_eq!(rs[0]["waiting_for_hosts"], json!(["xcode"]), "{rs}");
    }

    #[tokio::test]
    async fn queued_run_says_which_runner_it_waits_for() {
        let (app, st, _d) = app();
        let (a, t) = st
            .sched
            .db()
            .call(|c| {
                let doc =
                    agents::parse("---\nname: ios\nmodel: m\nrun_on: mac\n---\njob").map_err(|e| anyhow::anyhow!(e))?;
                let a = agents::save(c, None, &doc, audit::Who::SYSTEM)
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?
                    .id;
                let t = store::insert_simple_task(c, "t", "d", Some(&a))?.id;
                Ok((a, t))
            })
            .await
            .unwrap();
        st.sched.enqueue(&a, &t, "assignment").await.unwrap();
        let (_, q) = call(&app, "GET", "/queue", json!(null)).await;
        assert_eq!(q[0]["waiting_for_runner"], "mac", "{q}");
        let (_, rs) = call(&app, "GET", &format!("/tasks/{t}/runs"), json!(null)).await;
        assert_eq!(rs[0]["waiting_for_runner"], "mac", "{rs}");
    }

    #[tokio::test]
    async fn agent_mail_waits_for_a_person_and_goes_out_once() {
        let (app, st, _d) = app();
        let a = agent_id(&app, "writer").await;
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "t"})).await;
        let tid = t["id"].as_str().unwrap().to_owned();
        let (a2, t2) = (a.clone(), tid.clone());
        let m = st
            .sched
            .db()
            .call(move |c| mail::draft(c, &t2, &a2, &["kim@example.org".into()], "Offer", "Hello Kim"))
            .await
            .unwrap();
        let decide = format!("/mails/{}/decide", m.id);
        let (s, e) = call(&app, "POST", &decide, json!({"send": true})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "no SMTP access set up: {e}");
        let (url, server) = crate::worker::mail::tests::fake_smtp().await;
        call(&app, "PUT", "/secrets/MAIL_SMTP_URL", json!({"value": url})).await;
        call(
            &app,
            "PUT",
            "/secrets/MAIL_FROM",
            json!({"value": "HyperHQ <hq@example.org>"}),
        )
        .await;
        let (s, sent) = call(&app, "POST", &decide, json!({"send": true})).await;
        assert_eq!((s, sent["status"].as_str()), (StatusCode::OK, Some("sent")), "{sent}");
        assert!(server.await.unwrap().contains("Hello Kim"));
        let (s, _) = call(&app, "POST", &decide, json!({"send": true})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "sent once");
    }

    #[tokio::test]
    async fn member_patch_changes_only_what_it_names() {
        let (app, _st, _d) = app();
        member(&app, "lead", "admin").await;
        call(&app, "PUT", "/members/ada", json!({"name": "Ada", "role": "admin"})).await;
        let patch = |b| call(&app, "PATCH", "/members/ada", b);
        assert_eq!(patch(json!({"reports_to": "lead"})).await.0, StatusCode::NO_CONTENT);
        assert_eq!(patch(json!({"role": "member"})).await.0, StatusCode::NO_CONTENT);
        let ada = |list: serde_json::Value| {
            list.as_array()
                .unwrap()
                .iter()
                .find(|x| x["user_id"] == "ada")
                .cloned()
                .unwrap()
        };
        let a = ada(call(&app, "GET", "/members", json!(null)).await.1);
        assert_eq!(
            (a["role"].as_str(), a["reports_to"].as_str(), a["name"].as_str()),
            (Some("member"), Some("lead"), Some("Ada"))
        );
        assert_eq!(patch(json!({"reports_to": "ada"})).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(patch(json!({"reports_to": ""})).await.0, StatusCode::NO_CONTENT);
        assert_eq!(
            ada(call(&app, "GET", "/members", json!(null)).await.1)["reports_to"],
            serde_json::Value::Null
        );
        let nobody = call(&app, "PATCH", "/members/nobody", json!({"role": "admin"})).await.0;
        assert_eq!(nobody, StatusCode::NOT_FOUND, "a patch never adds a member");
        let m = Some(("ada", false));
        assert_eq!(
            call_as(&app, m, "PATCH", "/members/ada", json!({"role": "admin"}))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn directory_sync_sets_roles_and_keeps_the_team_lead() {
        let (app, _st, _d) = app();
        member(&app, "lead", "admin").await;
        call(
            &app,
            "PUT",
            "/members/ada",
            json!({"name": "Ada", "role": "member", "reports_to": "lead"}),
        )
        .await;
        let m = Some(("m", false));
        assert_eq!(
            call_as(
                &app,
                m,
                "PUT",
                "/members/ada/sync",
                json!({"name": "Ada", "role": "admin"})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(
                &app,
                "PUT",
                "/members/ada/sync",
                json!({"name": "Ada L.", "role": "member"})
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        let (_, list) = call(&app, "GET", "/members", json!(null)).await;
        let ada = list
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["user_id"] == "ada")
            .unwrap()
            .clone();
        assert_eq!(
            (ada["role"].as_str(), ada["reports_to"].as_str()),
            (Some("member"), Some("lead"))
        );
        call(&app, "PUT", "/members/lead/sync", json!({"name": "Lead", "role": null})).await;
        let (_, list) = call(&app, "GET", "/members", json!(null)).await;
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(
            list[0]["reports_to"],
            serde_json::Value::Null,
            "a removed lead leads nobody"
        );
    }

    #[tokio::test]
    async fn deck_mirror_both_ways_and_keeps_both_versions_on_conflict() {
        let (app, st, _d) = app();
        let (url, deck) = crate::worker::nextcloud::tests::fake_deck().await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "home"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        assert_eq!(
            call(&app, "POST", "/nextcloud/sync", json!(null)).await.0,
            StatusCode::BAD_REQUEST,
            "not set up"
        );
        call(
            &app,
            "PUT",
            "/secrets/NEXTCLOUD_MIRROR_PASSWORD",
            json!({"value": "app-pw"}),
        )
        .await;
        assert_eq!(
            call(&app, "PUT", "/nextcloud", json!({"url": url, "user": "hq"}))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        let typo = json!({"board_id": 1, "stacks": {"open": 10, "Done": 30}});
        let (s, _) = call(&app, "PUT", &format!("/projects/{pid}/deck"), typo).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "only real statuses map to stacks");
        let map = json!({"board_id": 1, "stacks": {"open": 10, "in_progress": 20, "done": 30}});
        assert_eq!(
            call(&app, "PUT", &format!("/projects/{pid}/deck"), map).await.0,
            StatusCode::NO_CONTENT
        );
        let (_, t) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "Renew certs", "project_id": pid}),
        )
        .await;
        let tid = t["id"].as_str().unwrap().to_owned();
        let sync = || call(&app, "POST", "/nextcloud/sync", json!(null));
        // Two passes at once (the loop and a click): the task still gets one card.
        let (one, two) = tokio::join!(sync(), sync());
        assert_eq!(
            one.1["changed"].as_i64().unwrap() + two.1["changed"].as_i64().unwrap(),
            1
        );
        {
            let d = deck.lock().unwrap();
            assert_eq!(d.cards.len(), 1);
            assert_eq!(
                (d.cards[0].0, d.cards[0].1["title"].as_str()),
                (10, Some("Renew certs"))
            );
        }
        assert_eq!(sync().await.1["changed"], 0, "nothing changed, nothing written");
        // Blocked has no stack of its own (it shares open's): a text edit in Deck keeps it blocked.
        call(&app, "PATCH", &format!("/tasks/{tid}"), json!({"status": "blocked"})).await;
        sync().await;
        {
            let mut d = deck.lock().unwrap();
            d.cards[0].1["description"] = json!("more detail");
            d.cards[0].1["lastModified"] = json!(4000);
        }
        sync().await;
        let (_, t) = call(&app, "GET", &format!("/tasks/{tid}"), json!(null)).await;
        assert_eq!(
            (t["task"]["description"].as_str(), t["task"]["status"].as_str()),
            (Some("more detail"), Some("blocked"))
        );
        // Someone moves the card to Done and renames it in Deck.
        {
            let mut d = deck.lock().unwrap();
            d.cards[0].0 = 30;
            d.cards[0].1["title"] = json!("Renew TLS certs");
            d.cards[0].1["lastModified"] = json!(5000);
        }
        sync().await;
        let (_, t) = call(&app, "GET", &format!("/tasks/{tid}"), json!(null)).await;
        assert_eq!(
            (t["task"]["title"].as_str(), t["task"]["status"].as_str()),
            (Some("Renew TLS certs"), Some("done"))
        );
        // A due date set in Deck survives HyperHQ's next push of the text.
        deck.lock().unwrap().cards[0].1["duedate"] = json!("2026-12-01T00:00:00+00:00");
        call(
            &app,
            "PATCH",
            &format!("/tasks/{tid}"),
            json!({"title": "Renew all TLS certs"}),
        )
        .await;
        sync().await;
        {
            let d = deck.lock().unwrap();
            assert_eq!(d.cards[0].1["title"], "Renew all TLS certs");
            assert_eq!(d.cards[0].1["duedate"], "2026-12-01T00:00:00+00:00", "kept");
        }
        // Both sides change: HyperHQ wins, Deck's text lands in the thread.
        call(&app, "PATCH", &format!("/tasks/{tid}"), json!({"description": "ours"})).await;
        {
            let mut d = deck.lock().unwrap();
            d.cards[0].1["description"] = json!("theirs");
            d.cards[0].1["lastModified"] = json!(9000);
        }
        sync().await;
        let (_, t) = call(&app, "GET", &format!("/tasks/{tid}"), json!(null)).await;
        assert_eq!(t["task"]["description"], "ours");
        assert!(
            t["comments"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["body"].as_str().unwrap().contains("theirs"))
        );
        assert_eq!(deck.lock().unwrap().cards[0].1["description"], "ours");
        // A card made in Deck becomes a task.
        deck.lock().unwrap().cards.push((20, json!({"id": 7, "title": "Check UPS", "description": "", "lastModified": 1, "archived": false, "deletedAt": 0})));
        sync().await;
        let (_, list) = call(&app, "GET", &format!("/tasks?project_id={pid}"), json!(null)).await;
        let ups = list
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["title"] == "Check UPS")
            .cloned()
            .unwrap();
        assert_eq!(ups["status"], "in_progress");
        // A linked task that is out of view (held for approval) never makes its card look new.
        let t2 = tid.clone();
        st.sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE tasks SET held=1 WHERE id=?1", [t2])?))
            .await
            .unwrap();
        let before = call(&app, "GET", &format!("/tasks?project_id={pid}"), json!(null))
            .await
            .1;
        sync().await;
        sync().await;
        let after = call(&app, "GET", &format!("/tasks?project_id={pid}"), json!(null))
            .await
            .1;
        assert_eq!(
            after.as_array().unwrap().len(),
            before.as_array().unwrap().len(),
            "no duplicate tasks"
        );
        assert_eq!(deck.lock().unwrap().cards.len(), 2, "no duplicate cards");
    }

    #[tokio::test]
    async fn documents_mirror_to_nextcloud_files_and_keep_both_on_conflict() {
        let (app, _st, _d) = app();
        let (url, files) = crate::worker::nextcloud::tests::fake_dav().await;
        call(
            &app,
            "PUT",
            "/secrets/NEXTCLOUD_MIRROR_PASSWORD",
            json!({"value": "app-pw"}),
        )
        .await;
        call(&app, "PUT", "/nextcloud", json!({"url": url, "user": "hq"})).await;
        let (s, e) = call(&app, "PUT", "/nextcloud/folders", json!({"path": "HyperHQ/Docs"})).await;
        assert_eq!(s, StatusCode::NO_CONTENT, "{e}");
        let (_, d) = call(&app, "POST", "/documents", json!({"title": "Runbook", "body": "v1"})).await;
        let id = d["id"].as_str().unwrap().to_owned();
        let sync = || call(&app, "POST", "/nextcloud/sync", json!(null));
        assert_eq!(sync().await.1["changed"], 1);
        assert_eq!(files.lock().unwrap()["HyperHQ/Docs/Runbook.md"].0, "v1");
        assert_eq!(sync().await.1["changed"], 0);
        // Edited in Nextcloud only: the document follows.
        files
            .lock()
            .unwrap()
            .insert("HyperHQ/Docs/Runbook.md".into(), ("v2 from Nextcloud".into(), 7));
        sync().await;
        let (_, d) = call(&app, "GET", &format!("/documents/{id}"), json!(null)).await;
        assert_eq!(
            (d["document"]["body"].as_str(), d["document"]["revision"].as_i64()),
            (Some("v2 from Nextcloud"), Some(2))
        );
        // Both sides: HyperHQ wins in the file, Nextcloud's text becomes its own page.
        call(
            &app,
            "PUT",
            &format!("/documents/{id}"),
            json!({"body": "v3 ours", "base_revision": 2}),
        )
        .await;
        files
            .lock()
            .unwrap()
            .insert("HyperHQ/Docs/Runbook.md".into(), ("v3 theirs".into(), 9));
        sync().await;
        assert_eq!(files.lock().unwrap()["HyperHQ/Docs/Runbook.md"].0, "v3 ours");
        let (_, list) = call(&app, "GET", "/documents?q=theirs", json!(null)).await;
        assert!(
            list[0]["title"]
                .as_str()
                .unwrap()
                .starts_with("Runbook (Nextcloud copy"),
            "{list}"
        );
        // A new file becomes a page.
        files
            .lock()
            .unwrap()
            .insert("HyperHQ/Docs/Ideas.md".into(), ("- one".into(), 1));
        sync().await;
        let (_, list) = call(&app, "GET", "/documents?q=one", json!(null)).await;
        assert!(list.as_array().unwrap().iter().any(|d| d["title"] == "Ideas"));
    }

    #[tokio::test]
    async fn skills_are_managed_by_agent_managers_and_readable_by_members() {
        let (app, _st, _d) = app();
        member(&app, "m", "member").await;
        let body = json!({"files": {"SKILL.md": "---\ndescription: Checks backups\n---\nRun the check."}});
        let m = Some(("m", false));
        assert_eq!(
            call_as(&app, m, "PUT", "/skills/backup-check", body.clone()).await.0,
            StatusCode::FORBIDDEN
        );
        let new_one = call(&app, "PUT", "/skills/backup-check?create=true", body.clone())
            .await
            .0;
        assert_eq!(new_one, StatusCode::OK);
        let again = call(&app, "PUT", "/skills/backup-check?create=true", body.clone())
            .await
            .0;
        assert_eq!(again, StatusCode::CONFLICT, "a new skill never replaces one");
        assert_eq!(call(&app, "PUT", "/skills/backup-check", body).await.0, StatusCode::OK);
        let (_, list) = call_as(&app, m, "GET", "/skills", json!(null)).await;
        assert_eq!(list[0]["description"], "Checks backups");
        let (_, s) = call_as(&app, m, "GET", "/skills/backup-check", json!(null)).await;
        assert!(s["files"]["SKILL.md"].as_str().unwrap().contains("Run the check."));
    }

    #[tokio::test]
    async fn a_project_overrides_a_setting_and_inherits_it_again() {
        let (app, _st, _d) = app();
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        call(
            &app,
            "PUT",
            "/settings/plan_approval",
            json!({"value": "off", "project_id": pid}),
        )
        .await;
        let (_, s) = call(&app, "GET", "/settings", json!(null)).await;
        assert_eq!(s["projects"][0]["value"], "off");
        let (st, _) = call(
            &app,
            "DELETE",
            &format!("/projects/{pid}/settings/plan_approval"),
            json!(null),
        )
        .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        let (_, s) = call(&app, "GET", "/settings", json!(null)).await;
        assert_eq!(s["projects"], json!([]));
    }

    #[tokio::test]
    async fn only_company_admins_point_a_project_at_a_folder_and_never_into_hyperhq() {
        let (app, st, d) = app();
        member(&app, "m", "member").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/m"),
            json!({"right": "manage"}),
        )
        .await;
        // Temporary directories share a parent with the test's data, so use the repository.
        let outside = std::env::current_dir().unwrap();
        let folder = json!({"folder": outside.to_str().unwrap()});
        let m = Some(("m", false));
        assert_eq!(
            call_as(&app, m, "PATCH", &format!("/projects/{pid}"), folder.clone())
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_as(&app, m, "PATCH", &format!("/projects/{pid}"), json!({"connectors": []}))
                .await
                .0,
            StatusCode::FORBIDDEN,
            "connectors carry secrets: company admins only"
        );
        assert_eq!(
            call_as(
                &app,
                m,
                "PATCH",
                &format!("/projects/{pid}"),
                json!({"description": "ok"})
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            call(&app, "PATCH", &format!("/projects/{pid}"), folder).await.0,
            StatusCode::OK
        );
        let company = st.sched.layout().company_dir;
        std::fs::create_dir_all(&company).unwrap();
        for bad in [
            company.to_str().unwrap(),
            "/",
            d.path().to_str().unwrap(),
            "/no/such/dir",
        ] {
            let (s, _) = call(&app, "PATCH", &format!("/projects/{pid}"), json!({"folder": bad})).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[tokio::test]
    async fn every_mutation_writes_audit() {
        let (app, st, _d) = app();
        let count = || async { st.sched.db().call(|c| audit::count(c)).await.unwrap() };
        let a = agent_id(&app, "a").await;
        assert_eq!(count().await, 1);
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        let (_, g) = call(&app, "POST", "/goals", json!({"title": "g"})).await;
        let gid = g["id"].as_str().unwrap().to_owned();
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "t"})).await;
        let tid = t["id"].as_str().unwrap().to_owned();
        let steps: Vec<(&str, String, serde_json::Value)> = vec![
            ("PUT", "/members/x".into(), json!({"name": "x", "role": "member"})),
            ("PATCH", format!("/projects/{pid}"), json!({"description": "d"})),
            ("PUT", format!("/projects/{pid}/rights/x"), json!({"right": "read"})),
            ("DELETE", format!("/projects/{pid}/rights/x"), json!(null)),
            ("PUT", "/mission".into(), json!({"text": "m"})),
            ("PATCH", format!("/goals/{gid}"), json!({"title": "g2"})),
            ("PATCH", format!("/tasks/{tid}"), json!({"labels": ["x"]})),
            ("POST", format!("/tasks/{tid}/comments"), json!({"body": "hi"})),
            ("DELETE", "/members/x".into(), json!(null)),
        ];
        let base = count().await;
        for (i, (m, uri, body)) in steps.iter().enumerate() {
            let (s, v) = call(&app, m, uri, body.clone()).await;
            assert!(s.is_success(), "{m} {uri}: {s} {v}");
            assert_eq!(
                count().await,
                base + i as i64 + 1,
                "{m} {uri} wrote exactly one audit row"
            );
        }
        let (_, log) = call(&app, "GET", "/audit", json!(null)).await;
        assert!(log.as_array().unwrap().iter().all(|e| e["actor_id"] == ADMIN));
        let _ = a;
    }

    #[tokio::test]
    async fn comment_author_comes_from_caller() {
        let (app, st, _d) = app();
        let a = agent_id(&app, "a").await;
        let (_, task) = call(&app, "POST", "/tasks", json!({"title":"t","assignee_agent_id": a})).await;
        st.sched
            .db()
            .call(|c| Ok(c.execute("UPDATE runs SET status='finished'", [])?))
            .await
            .unwrap();
        let uri = format!("/tasks/{}/comments", task["id"].as_str().unwrap());
        let (s, _) = call(
            &app,
            "POST",
            &uri,
            json!({"author_kind":"agent","author_id": a,"body":"forged"}),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "clients cannot set the author");
        let (s, c) = call(&app, "POST", &uri, json!({"body":"please also"})).await;
        assert_eq!(
            (s, c["author_kind"].clone(), c["author_id"].clone()),
            (StatusCode::CREATED, json!("human"), json!(ADMIN))
        );
        assert_eq!(queued(&st).await, 1, "a person's comment wakes the assignee");
    }

    #[tokio::test]
    async fn update_assigns_and_reopens() {
        let (app, st, _d) = app();
        let a = agent_id(&app, "a").await;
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
            call(&app, "PATCH", &uri, json!({"priority":"asap"})).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "PATCH", "/tasks/nope", json!({"status":"open"})).await.0,
            StatusCode::NOT_FOUND
        );
        let (s, t) = call(
            &app,
            "PATCH",
            &uri,
            json!({"assignee_agent_id": a, "labels": ["waiting for Torwart"], "priority": "high"}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            (t["labels"].clone(), t["priority"].clone()),
            (json!(["waiting for Torwart"]), json!("high"))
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
            call(&app, "POST", "/tasks/nope/comments", json!({"body":"x"})).await.0,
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
        agent_id(&app, "a").await;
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
        assert_eq!(
            call(&app, "POST", "/tasks", json!({"title":"t","project_id":"nope"}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn health_reports_the_queue() {
        let (app, _st, _d) = app();
        let (s, h) = call_as(&app, None, "GET", "/health", json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!((h["company"].clone(), h["queued"].clone()), (json!("lab"), json!(0)));
    }

    async fn queued_for(st: &WorkerState, task: &str) -> Vec<String> {
        let t = task.to_owned();
        st.sched
            .db()
            .call(move |c| {
                Ok(store::runs_for_task(c, &t)?
                    .into_iter()
                    .filter(|r| r.status == "queued")
                    .map(|r| r.trigger)
                    .collect())
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_persons_comment_reopens_a_done_task() {
        let (app, st, _d) = app();
        let a = agent_id(&app, "a").await;
        agent_id(&app, "b").await;
        for (assignee, end, body, status, runs) in [
            (Some(&a), "done", "one more thing", "open", vec!["comment"]),
            (Some(&a), "done", "@a one more thing", "open", vec!["comment"]),
            (Some(&a), "done", "@b what was this?", "done", vec!["mention"]),
            (None, "done", "thanks", "done", vec![]),
            (Some(&a), "cancelled", "@b hello", "cancelled", vec![]),
        ] {
            let (_, t) = call(
                &app,
                "POST",
                "/tasks",
                json!({"title":"t","assignee_agent_id": assignee}),
            )
            .await;
            let id = t["id"].as_str().unwrap().to_owned();
            call(&app, "PATCH", &format!("/tasks/{id}"), json!({"status": end})).await;
            st.sched
                .db()
                .call(|c| Ok(c.execute("UPDATE runs SET status='finished'", [])?))
                .await
                .unwrap();
            let (s, _) = call(&app, "POST", &format!("/tasks/{id}/comments"), json!({"body": body})).await;
            assert_eq!(s, StatusCode::CREATED);
            let i = id.clone();
            let now = st
                .sched
                .db()
                .call(move |c| Ok(store::get_task(c, &i)?.unwrap().status))
                .await
                .unwrap();
            assert_eq!(
                (now.as_str(), queued_for(&st, &id).await),
                (status, runs.iter().map(|r| r.to_string()).collect()),
                "{body}"
            );
        }
    }

    #[tokio::test]
    async fn assignment_waits_for_dependencies() {
        let (app, st, _d) = app();
        let a = agent_id(&app, "a").await;
        let (_, first) = call(&app, "POST", "/tasks", json!({"title": "A"})).await;
        let first = first["id"].as_str().unwrap().to_owned();
        let (s, second) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "B", "assignee_agent_id": a, "depends_on": [first]}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let second = second["id"].as_str().unwrap().to_owned();
        assert!(queued_for(&st, &second).await.is_empty(), "B waits for A");
        let (_, view) = call(&app, "GET", &format!("/tasks/{second}"), json!(null)).await;
        assert_eq!(view["depends_on"], json!([first]));
        call(&app, "PATCH", &format!("/tasks/{first}"), json!({"status": "done"})).await;
        assert_eq!(queued_for(&st, &second).await, ["dependency_done"]);
        let (s, _) = call(
            &app,
            "POST",
            &format!("/tasks/{first}/dependencies"),
            json!({"depends_on": second}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "cycle rejected");
    }

    #[tokio::test]
    async fn task_list_names_the_unfinished_tasks_each_task_blocks() {
        let (app, _st, _d) = app();
        let id = |v: (StatusCode, serde_json::Value)| v.1["id"].as_str().unwrap().to_owned();
        let a = id(call(&app, "POST", "/tasks", json!({"title": "A"})).await);
        let b = id(call(&app, "POST", "/tasks", json!({"title": "B", "depends_on": [a]})).await);
        let c = id(call(&app, "POST", "/tasks", json!({"title": "C", "depends_on": [a, b]})).await);
        let blocks = |list: serde_json::Value, t: &str| {
            list.as_array().unwrap().iter().find(|x| x["id"] == t).unwrap()["blocks"].clone()
        };
        let (s, list) = call(&app, "GET", "/tasks", json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        let mut on_a: Vec<String> = serde_json::from_value(blocks(list.clone(), &a)).unwrap();
        on_a.sort();
        let mut want = vec![b.clone(), c.clone()];
        want.sort();
        assert_eq!(on_a, want);
        assert_eq!(blocks(list.clone(), &b), json!([c]));
        assert_eq!(blocks(list, &c), json!([]));
        // A finished dependent no longer waits.
        call(&app, "PATCH", &format!("/tasks/{c}"), json!({"status": "cancelled"})).await;
        let (_, list) = call(&app, "GET", "/tasks", json!(null)).await;
        assert_eq!(blocks(list.clone(), &a), json!([b]));
        assert_eq!(blocks(list, &b), json!([]));
    }

    #[tokio::test]
    async fn parent_woken_when_subtasks_finish() {
        let (app, st, _d) = app();
        let lead = agent_id(&app, "lead").await;
        let (_, parent) = call(&app, "POST", "/tasks", json!({"title": "P", "assignee_agent_id": lead})).await;
        let parent = parent["id"].as_str().unwrap().to_owned();
        st.sched
            .db()
            .call(|c| Ok(c.execute("UPDATE runs SET status='finished'", [])?))
            .await
            .unwrap();
        let (_, k) = call(&app, "POST", "/tasks", json!({"title": "K", "parent_task_id": parent})).await;
        let k = k["id"].as_str().unwrap().to_owned();
        let (_, view) = call(&app, "GET", &format!("/tasks/{parent}"), json!(null)).await;
        assert_eq!(view["children"], json!([k]));
        call(&app, "PATCH", &format!("/tasks/{k}"), json!({"status": "done"})).await;
        assert_eq!(queued_for(&st, &parent).await, ["children_done"]);
    }

    #[tokio::test]
    async fn people_add_subtasks_only_with_write_right_in_the_parents_project() {
        let (app, st, _d) = app();
        member(&app, "w", "member").await;
        member(&app, "r", "member").await;
        let lead = agent_id(&app, "lead").await;
        let helper = agent_id(&app, "helper").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        let (_, other) = call(&app, "POST", "/projects", json!({"name": "other"})).await;
        let (_, g) = call(&app, "POST", "/goals", json!({"title": "G"})).await;
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/r"),
            json!({"right": "read"}),
        )
        .await;
        let (_, parent) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "P", "assignee_agent_id": lead, "project_id": pid, "goal_id": g["id"]}),
        )
        .await;
        let parent = parent["id"].as_str().unwrap().to_owned();
        st.sched
            .db()
            .call(|c| Ok(c.execute("UPDATE runs SET status='finished'", [])?))
            .await
            .unwrap();
        let view = |u: &'static str| {
            let (app, uri) = (app.clone(), format!("/tasks/{parent}"));
            async move { call_as(&app, Some((u, false)), "GET", &uri, json!(null)).await.1 }
        };
        assert_eq!(view("w").await["may_write"], true);
        assert_eq!(view("r").await["may_write"], false);

        // A reader of the parent's project may not add one, not even by naming a project of their own.
        for body in [
            json!({"title": "S", "parent_task_id": parent}),
            json!({"title": "S", "parent_task_id": parent, "project_id": other["id"]}),
        ] {
            let (s, _) = call_as(&app, Some(("r", false)), "POST", "/tasks", body).await;
            assert_eq!(s, StatusCode::FORBIDDEN);
        }

        let (_, first) = call_as(
            &app,
            Some(("w", false)),
            "POST",
            "/tasks",
            json!({"title": "First", "parent_task_id": parent}),
        )
        .await;
        let first = first["id"].as_str().unwrap().to_owned();
        let (s, second) = call_as(
            &app,
            Some(("w", false)),
            "POST",
            "/tasks",
            json!({"title": "Second", "parent_task_id": parent, "assignee_agent_id": helper, "depends_on": [first]}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{second}");
        assert_eq!(second["project_id"], pid, "the parent's project");
        assert_eq!(second["goal_id"], g["id"], "the parent's goal");
        let second = second["id"].as_str().unwrap().to_owned();
        assert!(queued_for(&st, &second).await.is_empty(), "waits for First");

        call(&app, "PATCH", &format!("/tasks/{first}"), json!({"status": "done"})).await;
        assert_eq!(queued_for(&st, &second).await, ["dependency_done"]);
        assert!(queued_for(&st, &parent).await.is_empty(), "Second is still open");
        call(&app, "PATCH", &format!("/tasks/{second}"), json!({"status": "done"})).await;
        assert_eq!(queued_for(&st, &parent).await, ["children_done"]);
    }

    #[tokio::test]
    async fn a_subtask_without_project_stays_in_the_parents_department_off_its_inbox() {
        let (app, _st, _d) = app();
        member(&app, "w", "member").await;
        let lead = agent_id(&app, "lead").await;
        let (_, ops) = call(&app, "POST", "/departments", json!({"name": "ops"})).await;
        let (_, parent) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "P", "department_id": ops["id"], "assignee_agent_id": lead}),
        )
        .await;
        let (s, sub) = call_as(
            &app,
            Some(("w", false)),
            "POST",
            "/tasks",
            json!({"title": "S", "parent_task_id": parent["id"]}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{sub}");
        assert_eq!(
            sub["department_id"], ops["id"],
            "the parent's department, not the creator's"
        );
        assert_eq!(sub["triage"], false, "an inherited department is no handover");
    }

    #[tokio::test]
    async fn agent_md_import_edit_restore_and_pause() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let md = "---\nname: heimdall\nmodel: m\nrole: manager\n---\nYou guard the gate.";
        assert_eq!(
            call_as(
                &app,
                Some(("m", false)),
                "POST",
                "/agents/import",
                json!({"agent_md": md})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let (s, a) = call(&app, "POST", "/agents/import", json!({"agent_md": md})).await;
        assert_eq!(s, StatusCode::CREATED, "{a}");
        assert_eq!(a["effort"], "high", "managers default to high effort");
        let id = a["id"].as_str().unwrap().to_owned();
        let (s, _) = call(
            &app,
            "POST",
            "/agents/import",
            json!({"agent_md": "---\nname: x\nmodel: m\nbogus: 1\n---\n"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let edited = md.replace("You guard the gate.", "You watch the bridge.");
        let (s, _) = call(
            &app,
            "PUT",
            &format!("/agents/{id}/agent.md"),
            json!({"agent_md": edited}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (_, revs) = call(&app, "GET", &format!("/agents/{id}/revisions"), json!(null)).await;
        assert_eq!(revs.as_array().unwrap().len(), 2);
        let (s, restored) = call(&app, "POST", &format!("/agents/{id}/revisions/1/restore"), json!(null)).await;
        assert_eq!(
            (s, restored["prompt"].clone()),
            (StatusCode::OK, json!("You guard the gate."))
        );
        let (_, revs) = call(&app, "GET", &format!("/agents/{id}/revisions"), json!(null)).await;
        assert_eq!(revs.as_array().unwrap().len(), 3, "restore adds a revision");
        // An editor that loaded revision 2 must not undo revision 3.
        let stale = json!({"agent_md": edited, "base_revision": 2});
        let (s, _) = call(&app, "PUT", &format!("/agents/{id}/agent.md"), stale).await;
        assert_eq!(s, StatusCode::CONFLICT);
        let fresh = json!({"agent_md": edited, "base_revision": 3});
        let (s, _) = call(&app, "PUT", &format!("/agents/{id}/agent.md"), fresh).await;
        assert_eq!(s, StatusCode::OK);
        // The form editor reads and writes the same document as fields.
        let (s, mut doc) = call(&app, "GET", &format!("/agents/{id}/doc"), json!(null)).await;
        assert_eq!((s, doc["front"]["role"].clone()), (StatusCode::OK, json!("manager")));
        doc["front"]["title"] = json!("Gatekeeper");
        let body = json!({"front": doc["front"], "prompt": "  You hold the line.\n", "base_revision": 4});
        let (s, a) = call(&app, "PUT", &format!("/agents/{id}/doc"), body).await;
        assert_eq!(
            (s, a["title"].clone(), a["prompt"].clone()),
            (StatusCode::OK, json!("Gatekeeper"), json!("You hold the line."))
        );
        let bad = json!({"front": {"name": "heimdall", "model": "m", "effort": "huge"}});
        assert_eq!(
            call(&app, "PUT", &format!("/agents/{id}/doc"), bad).await.0,
            StatusCode::BAD_REQUEST
        );
        // Paused agents keep their queue but start nothing.
        let (_, p) = call(&app, "PATCH", &format!("/agents/{id}"), json!({"paused": true})).await;
        assert_eq!(p["paused"], true);
        call(&app, "POST", "/tasks", json!({"title": "t", "assignee_agent_id": id})).await;
        assert_eq!(queued(&st).await, 1);
        assert_eq!(st.sched.tick().await.unwrap(), 0);
    }

    async fn call_bearer(app: &Router, token: &str, method: &str, uri: &str, body: serde_json::Value) -> StatusCode {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(if body.is_null() {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    /// Who shares what, as (user, shares); everyone else must not get the note.
    async fn note_readers(app: &Router, note: &str, readers: &[&str]) {
        for user in ["mo", "eve", "pat", ADMIN, "stranger"] {
            let who = Some((user, user == ADMIN));
            let (s, n) = call_as(app, who, "GET", &format!("/notes/{note}"), json!(null)).await;
            let reads = readers.contains(&user);
            assert_eq!(s == StatusCode::OK, reads, "{user} reads, got {s}");
            if !reads {
                assert_eq!((s, n), (StatusCode::NOT_FOUND, json!({"error": "not found"})), "{user}");
            }
            let (_, list) = call_as(app, who, "GET", "/notes", json!(null)).await;
            let listed = list.as_array().is_some_and(|l| l.iter().any(|n| n["id"] == note));
            assert_eq!(listed, reads, "{user} lists");
            assert!(reads || !list.to_string().contains("SECRET-IDEA"), "{user}");
        }
    }

    /// Org model spec §9: a note is its author's. Not an admin, not another member, not a service
    /// key and not an agent (neither on the people API nor through any MCP tool) gets it.
    #[tokio::test]
    async fn a_note_is_private() {
        let (app, st, _d) = app();
        for m in ["mo", "eve", "pat"] {
            member(&app, m, "member").await;
        }
        let mo = Some(("mo", false));
        let (s, note) = call_as(&app, mo, "POST", "/notes", json!({"body": "# SECRET-IDEA\nbuy a boat"})).await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(
            (note["author"].clone(), note["shares"].clone()),
            (json!("mo"), json!([]))
        );
        let id = note["id"].as_str().unwrap().to_owned();
        let path = format!("/notes/{id}");
        note_readers(&app, &id, &["mo"]).await;

        // Nobody but the author changes, deletes or turns it; for them it does not exist.
        for user in [("eve", false), (ADMIN, true), ("stranger", false)] {
            for (m, p, body) in [
                ("PATCH", path.clone(), json!({"body": "x"})),
                ("DELETE", path.clone(), json!(null)),
                ("POST", format!("{path}/task"), json!({})),
            ] {
                let s = call_as(&app, Some(user), m, &p, body).await.0;
                assert_eq!(s, StatusCode::NOT_FOUND, "{} {m} {p}", user.0);
            }
        }
        // A stranger writes no notes either.
        let s = call_as(&app, Some(("stranger", false)), "POST", "/notes", json!({"body": "x"}))
            .await
            .0;
        assert_eq!(s, StatusCode::NOT_FOUND);

        // A service key with every scope: no note route is open to keys.
        let scopes: Vec<&str> = KEY_ROUTES.iter().map(|(_, _, s)| *s).collect();
        let (_, k) = call(&app, "POST", "/service-keys", json!({"name": "k", "scopes": scopes})).await;
        let key = k["token"].as_str().unwrap();
        for (m, p) in [("GET", "/notes"), ("GET", path.as_str()), ("PATCH", path.as_str())] {
            assert_eq!(
                call_bearer(&app, key, m, p, json!({})).await,
                StatusCode::FORBIDDEN,
                "key {m} {p}"
            );
        }

        // An agent in a live run: no identity on the people API, and no tool returns the note.
        let (token, hash) = crate::auth::new_token();
        st.sched
            .db()
            .call(move |c| {
                let agent = store::insert_agent(c, "a", "m", "medium", "p", &Default::default())?;
                let t = store::insert_simple_task(c, "main", "d", Some(&agent.id))?;
                let run = store::enqueue_run(c, &agent.id, &t.id, "assignment", 1, 0)?.unwrap();
                store::mark_running(c, &run)?;
                c.execute("UPDATE runs SET token_hash=?2 WHERE id=?1", params![run, hash])?;
                Ok(())
            })
            .await
            .unwrap();
        let both = app.clone().merge(mcp_router(st.clone()));
        let as_run = |method: &str, uri: &str, body: serde_json::Value| {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .header("authorization", format!("Run {token}"))
                .body(Body::from(body.to_string()))
                .unwrap();
            let both = both.clone();
            async move {
                let resp = both.oneshot(req).await.unwrap();
                let status = resp.status();
                let bytes = resp.into_body().collect().await.unwrap().to_bytes();
                (status, String::from_utf8_lossy(&bytes).into_owned())
            }
        };
        for p in ["/notes", path.as_str()] {
            assert_eq!(
                as_run("GET", p, json!(null)).await.0,
                StatusCode::UNAUTHORIZED,
                "run token, {p}"
            );
        }
        for (tool, args) in [
            ("get_task", json!({"task_id": id})),
            ("get_comments", json!({"task_id": id})),
            ("read_knowledge", json!({"id": id})),
            ("read_knowledge", json!({"query": "SECRET-IDEA"})),
            ("read_knowledge", json!({})),
            ("search", json!({"query": "SECRET-IDEA"})),
            ("list_inbox", json!({})),
            ("get_approval", json!({"request_id": id})),
            ("get_note", json!({"id": id})),
        ] {
            let (s, out) = as_run("POST", "/mcp/call", json!({"name": tool, "arguments": args})).await;
            assert_eq!(s, StatusCode::OK, "{tool}");
            assert!(!out.contains("SECRET-IDEA") && !out.contains("boat"), "{tool}: {out}");
        }
        // The tools' code never names the tables.
        let mcp = include_str!("mcp.rs");
        assert!(!mcp[..mcp.find("mod tests").unwrap()].contains("notes"));

        // The audit log, which admins read, names the note but not its text.
        let (_, log) = call(&app, "GET", "/audit", json!(null)).await;
        assert!(log.to_string().contains("note.create") && !log.to_string().contains("SECRET-IDEA"));

        // The author edits and deletes.
        let (s, n) = call_as(&app, mo, "PATCH", &path, json!({"body": "SECRET-IDEA 2"})).await;
        assert_eq!((s, n["body"].clone()), (StatusCode::OK, json!("SECRET-IDEA 2")));
        assert_eq!(
            call_as(&app, mo, "DELETE", &path, json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
        note_readers(&app, &id, &[]).await;
    }

    #[tokio::test]
    async fn a_shared_note_is_read_only() {
        let (app, _st, _d) = app();
        for m in ["mo", "eve", "pat"] {
            member(&app, m, "member").await;
        }
        let id = |v: (StatusCode, serde_json::Value)| v.1["id"].as_str().unwrap().to_owned();
        // eve is in Ops; pat has a right on a project of Lab, which leo leads.
        let ops = id(call(&app, "POST", "/departments", json!({"name": "Ops"})).await);
        let (s, _) = call(&app, "PUT", &format!("/departments/{ops}/members/eve"), json!(null)).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let lab = id(call(&app, "POST", "/departments", json!({"name": "Lab"})).await);
        let project = id(call(
            &app,
            "POST",
            "/projects",
            json!({"name": "rocket", "department_id": lab}),
        )
        .await);
        let (s, _) = call(
            &app,
            "PUT",
            &format!("/projects/{project}/rights/pat"),
            json!({"right": "read"}),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);

        let mo = Some(("mo", false));
        let note = id(call_as(&app, mo, "POST", "/notes", json!({"body": "SECRET-IDEA"})).await);
        let path = format!("/notes/{note}");
        let share = |shares: serde_json::Value| call_as(&app, mo, "PATCH", &path, json!({"shares": shares}));

        for (shares, readers) in [
            (json!([{"kind": "user", "id": "eve"}]), vec!["mo", "eve"]),
            (json!([{"kind": "department", "id": ops}]), vec!["mo", "eve"]),
            (json!([{"kind": "project", "id": project}]), vec!["mo", "pat"]),
            (
                json!([{"kind": "department", "id": ops}, {"kind": "user", "id": "pat"}]),
                vec!["mo", "eve", "pat"],
            ),
        ] {
            let (s, n) = share(shares.clone()).await;
            assert_eq!(
                (s, n["shares"].clone()),
                (StatusCode::OK, shares),
                "the author sees the shares"
            );
            note_readers(&app, &note, &readers).await;
        }
        // A reader reads: no shares list, no edit, no delete, no task.
        let pat = Some(("pat", false));
        let (_, n) = call_as(&app, pat, "GET", &path, json!(null)).await;
        assert_eq!(
            (n["body"].clone(), n["shares"].clone()),
            (json!("SECRET-IDEA"), json!([]))
        );
        for (m, p, body) in [
            ("PATCH", path.clone(), json!({"body": "x"})),
            ("PATCH", path.clone(), json!({"shares": []})),
            ("DELETE", path.clone(), json!(null)),
            ("POST", format!("{path}/task"), json!({})),
        ] {
            assert_eq!(
                call_as(&app, pat, m, &p, body).await.0,
                StatusCode::FORBIDDEN,
                "{m} {p}"
            );
        }
        // The lead of a department it is shared with reads too.
        let (s, _) = call(
            &app,
            "PATCH",
            &format!("/departments/{ops}"),
            json!({"lead_user_id": "pat"}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        share(json!([{"kind": "department", "id": ops}])).await;
        note_readers(&app, &note, &["mo", "eve", "pat"]).await;

        for bad in [
            json!([{"kind": "user", "id": "mo"}]),
            json!([{"kind": "user", "id": "nobody"}]),
            json!([{"kind": "department", "id": "nope"}]),
            json!([{"kind": "project", "id": ops}]),
            json!([{"kind": "agent", "id": "a"}]),
        ] {
            assert_eq!(share(bad.clone()).await.0, StatusCode::BAD_REQUEST, "{bad}");
        }
        // Unshared, it is the author's alone again.
        assert_eq!(share(json!([])).await.0, StatusCode::OK);
        note_readers(&app, &note, &["mo"]).await;
    }

    #[tokio::test]
    async fn a_note_becomes_a_task() {
        let (app, _st, _d) = app();
        member(&app, "mo", "member").await;
        let mo = Some(("mo", false));
        let (_, empty) = call_as(&app, mo, "POST", "/notes", json!({})).await;
        let turn = async |id: &serde_json::Value, body| {
            call_as(&app, mo, "POST", &format!("/notes/{}/task", id.as_str().unwrap()), body).await
        };
        assert_eq!(turn(&empty["id"], json!({})).await.0, StatusCode::BAD_REQUEST);

        let (_, ops) = call(&app, "POST", "/departments", json!({"name": "Ops"})).await;
        let (_, note) = call_as(
            &app,
            mo,
            "POST",
            "/notes",
            json!({"body": "## Buy a boat\n\nA red one."}),
        )
        .await;
        let (s, task) = turn(&note["id"], json!({"department_id": ops["id"]})).await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(
            (
                task["title"].clone(),
                task["description"].clone(),
                task["department_id"].clone()
            ),
            (
                json!("Buy a boat"),
                json!("## Buy a boat\n\nA red one."),
                ops["id"].clone()
            )
        );
        // The note stays and links to its task; it becomes one only once.
        let (_, n) = call_as(
            &app,
            mo,
            "GET",
            &format!("/notes/{}", note["id"].as_str().unwrap()),
            json!(null),
        )
        .await;
        assert_eq!(
            (n["task_id"].clone(), n["body"].clone()),
            (task["id"].clone(), json!("## Buy a boat\n\nA red one."))
        );
        assert_eq!(turn(&note["id"], json!({})).await.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn service_key_lifecycle() {
        let (app, st, _d) = app();
        let (s, k) = call(
            &app,
            "POST",
            "/service-keys",
            json!({"name": "deck-sync", "scopes": ["tasks:read"]}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let token = k["token"].as_str().unwrap().to_owned();
        assert!(token.starts_with("ghq_sk_lab_"));
        assert_eq!(
            call_bearer(&app, &token, "GET", "/tasks", json!(null)).await,
            StatusCode::OK
        );
        assert_eq!(
            call_bearer(&app, &token, "POST", "/tasks", json!({"title": "t"})).await,
            StatusCode::FORBIDDEN
        );
        for (m, uri) in [
            ("GET", "/members"),
            ("GET", "/inbox"),
            ("GET", "/agents"),
            ("GET", "/service-keys"),
            ("GET", "/mission"),
            ("GET", "/search?q=t"),
        ] {
            assert_eq!(
                call_bearer(&app, &token, m, uri, json!(null)).await,
                StatusCode::FORBIDDEN,
                "{uri}"
            );
        }
        assert_eq!(
            call_bearer(&app, &token, "GET", "/audit", json!(null)).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_bearer(&app, "ghq_sk_lab_wrong", "GET", "/tasks", json!(null)).await,
            StatusCode::UNAUTHORIZED
        );
        let (_, list) = call(&app, "GET", "/service-keys", json!(null)).await;
        assert!(
            list[0].get("token").is_none() && list[0]["last_used_ms"].is_i64(),
            "{list}"
        );
        let (_, w) = call(
            &app,
            "POST",
            "/service-keys",
            json!({"name": "writer", "scopes": ["tasks:read", "tasks:write"]}),
        )
        .await;
        let writer = w["token"].as_str().unwrap().to_owned();
        assert_eq!(
            call_bearer(&app, &writer, "POST", "/tasks", json!({"title": "from a timer"})).await,
            StatusCode::CREATED
        );
        let (_, log) = call(&app, "GET", "/audit", json!(null)).await;
        assert!(
            log.as_array()
                .unwrap()
                .iter()
                .any(|e| e["actor_kind"] == "service_key" && e["action"] == "task.create")
        );
        let id = k["id"].as_str().unwrap();
        assert_eq!(
            call(&app, "POST", &format!("/service-keys/{id}/revoke"), json!(null))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call_bearer(&app, &token, "GET", "/tasks", json!(null)).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&app, "POST", "/service-keys", json!({"name": "x", "scopes": ["admin"]}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let _ = st;
    }

    #[tokio::test]
    async fn mention_wakes_mentioned_agent_once() {
        let (app, st, _d) = app();
        let owner = agent_id(&app, "owner").await;
        let helper = agent_id(&app, "helper").await;
        let (_, task) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "t", "assignee_agent_id": owner}),
        )
        .await;
        let t = task["id"].as_str().unwrap().to_owned();
        let (o, h) = ((owner, "comment".to_owned()), (helper, "mention".to_owned()));
        // (comment, answers an open question, runs it queues)
        let cases = [
            ("@helper and @Helper, look; `@owner` is code", false, vec![h.clone()]),
            ("@helper and @owner, look", false, vec![o.clone(), h.clone()]),
            ("plain", false, vec![o.clone()]),
            ("Use sdb; @helper fyi", true, vec![o.clone(), h.clone()]),
        ];
        for (body, question, mut want) in cases {
            let t2 = t.clone();
            st.sched
                .db()
                .call(move |c| {
                    c.execute("UPDATE runs SET status='finished'", [])?;
                    if question {
                        c.execute(
                            "INSERT INTO inbox(id,kind,task_id,message,created_ms,updated_ms) VALUES('q','question',?1,'?',0,0)",
                            [&t2],
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
            call(&app, "POST", &format!("/tasks/{t}/comments"), json!({"body": body})).await;
            let t2 = t.clone();
            let mut runs = st
                .sched
                .db()
                .call(move |c| {
                    Ok(store::runs_for_task(c, &t2)?
                        .into_iter()
                        .filter(|r| r.status == "queued")
                        .map(|r| (r.agent_id, r.trigger))
                        .collect::<Vec<_>>())
                })
                .await
                .unwrap();
            runs.sort();
            want.sort();
            assert_eq!(runs, want, "{body}");
        }
    }

    #[tokio::test]
    async fn a_comment_says_it_answered_and_records_via() {
        let (app, st, _d) = app();
        let (_, task) = call(&app, "POST", "/tasks", json!({"title": "t"})).await;
        let t = task["id"].as_str().unwrap().to_owned();
        let t2 = t.clone();
        st.sched
            .db()
            .call(move |c| {
                c.execute(
                    "INSERT INTO inbox(id,kind,task_id,message,created_ms,updated_ms) VALUES('q','question',?1,'?',0,0)",
                    [&t2],
                )?;
                // The question's notification went out just now.
                c.execute(
                    "INSERT INTO notifications(id, user_id, kind, task_id, message, created_ms, sent_ms) VALUES('n', 'u', 'question', ?1, '?', ?2, ?2)",
                    params![t2, now_ms()],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let uri = format!("/tasks/{t}/comments");
        let post = |auth: (&'static str, String), via: &'static str| {
            let req = Request::builder()
                .method("POST")
                .uri(&uri)
                .header("content-type", "application/json")
                .header("x-hyperhq-via", via)
                .header(auth.0, auth.1);
            let req = if auth.0 == "x-hyperhq-user-id" {
                req.header("x-hyperhq-front", FRONT)
                    .header("x-hyperhq-instance-admin", "1")
            } else {
                req
            };
            app.clone()
                .oneshot(req.body(Body::from(json!({"body": "yes"}).to_string())).unwrap())
        };
        let last_via = || async {
            let log = st.sched.db().call(|c| audit::before(c, i64::MAX, 20)).await.unwrap();
            log.into_iter()
                .find(|e| e.action == "comment.create")
                .unwrap()
                .detail
                .get("via")
                .cloned()
        };
        let human = || ("x-hyperhq-user-id", ADMIN.to_owned());
        let body = |r: Response| async move {
            let bytes = r.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
        };
        let r = post(human(), "telegram").await.unwrap();
        assert_eq!(r.status(), StatusCode::CREATED);
        let v = body(r).await;
        assert_eq!(v["answered"], true);
        assert!(v["id"].is_string(), "{v}");
        assert_eq!(last_via().await, Some(json!("telegram")));
        let left: i64 = st
            .sched
            .db()
            .call(|c| Ok(c.query_row("SELECT count(*) FROM notifications WHERE id='n'", [], |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(
            left, 0,
            "the answer ends the repeat window, so a follow-up question is sent"
        );
        let v = body(post(human(), "telegram").await.unwrap()).await;
        assert_eq!(v["answered"], false);
        // Any other value is ignored.
        post(human(), "carrier-pigeon").await.unwrap();
        assert_eq!(last_via().await, None);
        // A service key cannot claim a channel.
        let (_, k) = call(
            &app,
            "POST",
            "/service-keys",
            json!({"name": "k", "scopes": ["comments:write"]}),
        )
        .await;
        let token = k["token"].as_str().unwrap();
        let r = post(("authorization", format!("Bearer {token}")), "telegram")
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::CREATED);
        assert_eq!(last_via().await, None);
    }

    #[tokio::test]
    async fn forged_identity_without_front_secret_is_401() {
        let (app, _st, _d) = app();
        let req = Request::builder()
            .uri("/tasks")
            .header("x-hyperhq-user-id", ADMIN)
            .header("x-hyperhq-instance-admin", "1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let req = Request::builder()
            .uri("/tasks")
            .header("x-hyperhq-front", "guessed")
            .header("x-hyperhq-user-id", ADMIN)
            .header("x-hyperhq-instance-admin", "1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn secrets_go_in_but_never_come_out() {
        let (app, _st, _d) = app();
        member(&app, "m", "member").await;
        let put = json!({"value": "ghp_supersecret"});
        assert_eq!(
            call(&app, "PUT", "/secrets/github:token", put.clone()).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call_as(&app, Some(("m", false)), "PUT", "/secrets/x", put.clone())
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(&app, "PUT", "/secrets/..%2Fx", put).await.0,
            StatusCode::BAD_REQUEST
        );
        let (s, list) = call(&app, "GET", "/secrets", json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(list[0]["name"], "github:token");
        assert!(
            !list.to_string().contains("ghp_supersecret"),
            "values are never returned"
        );
        let (_, log) = call(&app, "GET", "/audit", json!(null)).await;
        assert!(!log.to_string().contains("ghp_supersecret"), "nor audited");
        assert_eq!(
            call(&app, "DELETE", "/secrets/github:token", json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&app, "DELETE", "/secrets/github:token", json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn claude_credentials_are_listed_ordered_and_switched_back() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let new = |kind: &str, value: &str| json!({"kind": kind, "value": value});
        let (s, k1) = call(&app, "POST", "/credentials", new("api_key", "sk-ant-one")).await;
        assert_eq!(s, StatusCode::CREATED);
        let (_, sub) = call(&app, "POST", "/credentials", new("subscription", "sk-oat")).await;
        let (_, k2) = call(&app, "POST", "/credentials", new("api_key", "sk-ant-two")).await;
        let (k1, sub, k2) = (
            k1["id"].as_str().unwrap().to_owned(),
            sub["id"].as_str().unwrap().to_owned(),
            k2["id"].as_str().unwrap().to_owned(),
        );
        assert_eq!(
            call(&app, "POST", "/credentials", new("other", "x")).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call_as(&app, Some(("m", false)), "POST", "/credentials", new("api_key", "x"))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        // The old fixed names are not secrets any more.
        assert_eq!(
            call(&app, "PUT", "/secrets/ANTHROPIC_API_KEY", json!({"value": "x"}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let (_, d) = call(&app, "POST", "/departments", json!({"name": "Ops"})).await;
        let ops = d["id"].as_str().unwrap().to_owned();
        let (s, _) = call(
            &app,
            "POST",
            "/credentials",
            json!({"kind": "api_key", "value": "sk-dept", "label": "Ops key", "department_id": ops}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(
            call(
                &app,
                "POST",
                "/credentials",
                json!({"kind": "api_key", "value": "x", "department_id": "nope"})
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let (s, v) = call(&app, "GET", "/credentials", json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(!v.to_string().contains("sk-"), "values never come out: {v}");
        let labels = |v: &serde_json::Value| {
            v["company"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["label"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&v), ["API key 1", "Subscription", "API key 2"]);
        assert_eq!(v["active"]["credential"]["id"], k1.as_str());
        let dept = v["departments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == ops.as_str())
            .unwrap()
            .clone();
        assert_eq!(dept["active"]["credential"]["label"], "Ops key");
        // "API key 2 first".
        assert_eq!(
            call(&app, "PUT", "/credentials/order", json!({"ids": [k2, k1, sub]}))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&app, "PUT", "/credentials/order", json!({"ids": [k2]})).await.0,
            StatusCode::BAD_REQUEST
        );
        let (_, v) = call(&app, "GET", "/credentials", json!(null)).await;
        assert_eq!(labels(&v), ["API key 2", "API key 1", "Subscription"]);
        // Its credit runs out: runs use the next one, and the page says why.
        let k2c = k2.clone();
        st.sched
            .db()
            .call(move |c| crate::worker::credentials::mark_exhausted(c, &k2c, 1_000))
            .await
            .unwrap();
        let (_, v) = call(&app, "GET", "/credentials", json!(null)).await;
        assert_eq!(v["active"]["credential"]["id"], k1.as_str());
        assert_eq!(v["active"]["skipped"][0]["block"]["state"], "exhausted");
        assert_eq!(v["active"]["skipped"][0]["block"]["since_ms"], 1_000);
        assert_eq!(
            call(&app, "POST", &format!("/credentials/{k2}/reset"), json!(null))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        let (_, v) = call(&app, "GET", "/credentials", json!(null)).await;
        assert_eq!(v["active"]["credential"]["id"], k2.as_str());
        assert_eq!(
            call(
                &app,
                "PATCH",
                &format!("/credentials/{k2}"),
                json!({"label": "Team key", "value": "sk-new"})
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&app, "DELETE", &format!("/credentials/{k2}"), json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&app, "DELETE", &format!("/credentials/{k2}"), json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        let (_, v) = call(&app, "GET", "/credentials", json!(null)).await;
        assert_eq!(labels(&v), ["API key 1", "Subscription"]);
        let (_, secrets) = call(&app, "GET", "/secrets", json!(null)).await;
        assert!(
            !secrets.to_string().contains("claude:"),
            "credentials have their own page"
        );
    }

    #[tokio::test]
    async fn memory_files_are_confined_and_editable() {
        let (app, _st, _d) = app();
        let a = agent_id(&app, "a").await;
        let uri = format!("/agents/{a}/memory/notes.md");
        assert_eq!(
            call(&app, "PUT", &uri, json!({"text": "Disk sdb is the backup."}))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        let (_, list) = call(&app, "GET", &format!("/agents/{a}/memory"), json!(null)).await;
        assert_eq!(list[0]["name"], "notes.md");
        for bad_name in [".hidden", "..", "a%2Fb", "x%2F..%2F..%2Fsecret.key"] {
            let (s, _) = call(
                &app,
                "PUT",
                &format!("/agents/{a}/memory/{bad_name}"),
                json!({"text": "x"}),
            )
            .await;
            assert!(
                s == StatusCode::BAD_REQUEST || s == StatusCode::NOT_FOUND,
                "{bad_name}: {s}"
            );
        }
        member(&app, "m", "member").await;
        assert_eq!(
            call_as(&app, Some(("m", false)), "PUT", &uri, json!({"text": "x"}))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn mcp_socket_serves_only_mcp() {
        let (_app, st, _d) = app();
        let mcp = mcp_router(st);
        for uri in [
            "/tasks",
            "/members",
            "/secrets",
            "/health",
            "/internal/routines/r/webhook",
        ] {
            let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
            assert_eq!(
                mcp.clone().oneshot(req).await.unwrap().status(),
                StatusCode::NOT_FOUND,
                "{uri}"
            );
        }
    }

    #[tokio::test]
    async fn memory_api_never_follows_planted_links() {
        let (app, st, d) = app();
        let a = agent_id(&app, "a").await;
        let mem = st.sched.agent_memory_dir(&a);
        std::fs::create_dir_all(&mem).unwrap();
        let key = d.path().join("secret.key");
        std::fs::write(&key, "KEY").unwrap();
        std::os::unix::fs::symlink(&key, mem.join("MEMORY.md")).unwrap();
        let (s, _) = call(&app, "GET", &format!("/agents/{a}/memory/MEMORY.md"), json!(null)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "a link is not read");
        let (s, _) = call(
            &app,
            "PUT",
            &format!("/agents/{a}/memory/MEMORY.md"),
            json!({"text": "overwrite"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "nor written through");
        assert_eq!(std::fs::read_to_string(&key).unwrap(), "KEY");
    }

    #[tokio::test]
    async fn budgets_and_usage_api() {
        let (app, _st, _d) = app();
        member(&app, "m", "member").await;
        assert_eq!(
            call_as(
                &app,
                Some(("m", false)),
                "PUT",
                "/budgets/company/company",
                json!({"monthly_tokens": 5})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(&app, "PUT", "/budgets/company/company", json!({"monthly_tokens": 1000}))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&app, "PUT", "/budgets/agent/x", json!({"monthly_tokens": 5}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "PUT", "/budgets/project/nope", json!({"monthly_tokens": 5}))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "PUT", "/budgets/department/nope", json!({"monthly_tokens": 5}))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "PUT", "/budgets/department/general", json!({"monthly_tokens": 5}))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        let (s, u) = call(&app, "GET", "/usage?month=2026-10", json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(u["month"], "2026-10");
        assert_eq!(u["budgets"][0]["monthly_tokens"], 1000);
        assert_eq!(u["budgets"][1]["name"], "General");
        assert_eq!(
            call(&app, "GET", "/usage?month=oct", json!(null)).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "DELETE", "/budgets/company/company", json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
    }

    #[tokio::test]
    async fn webhook_body_is_passed_only_when_asked() {
        let (app, st, _d) = app();
        let (_, r) = call(
            &app,
            "POST",
            "/routines",
            json!({"name": "alarm", "task_title": "Look", "overlap": "parallel"}),
        )
        .await;
        let id = r["id"].as_str().unwrap().to_owned();
        assert_eq!(r["pass_body"], false, "off by default");
        call(&app, "PATCH", &format!("/routines/{id}"), json!({"enabled": true})).await;
        let (_, w) = call(&app, "POST", &format!("/routines/{id}/webhook"), json!(null)).await;
        let token = w["token"].as_str().unwrap().to_owned();
        let hook = async |token: &str, body: Vec<u8>, too_large: bool| {
            st.sched
                .db()
                .call(|c| Ok(c.execute("UPDATE routines SET last_fired_ms=NULL", [])?))
                .await
                .unwrap();
            let mut req = Request::builder()
                .method("POST")
                .uri(format!("/internal/routines/{id}/webhook"))
                .header("x-hyperhq-token", token);
            if too_large {
                req = req.header("x-hyperhq-body-too-large", "1");
            }
            let resp = app.clone().oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
            let status = resp.status();
            let v: serde_json::Value =
                serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
            (status, v)
        };
        let description = async |v: &serde_json::Value| {
            let task = v["task_id"].as_str().unwrap().to_owned();
            call(&app, "GET", &format!("/tasks/{task}"), json!(null))
                .await
                .1
                .to_string()
        };

        let (s, v) = hook(&token, b"disk full".to_vec(), true).await;
        assert_eq!(s, StatusCode::OK, "off: size and content do not matter");
        assert!(!description(&v).await.contains("disk full"));

        call(&app, "PATCH", &format!("/routines/{id}"), json!({"pass_body": true})).await;
        let (s, v) = hook(&token, b"disk full".to_vec(), false).await;
        assert_eq!(s, StatusCode::OK);
        assert!(description(&v).await.contains("disk full"));

        let long = vec![b'a'; routines::WEBHOOK_BODY_MAX + 1];
        for (body, too_large, want) in [
            (vec![], true, StatusCode::PAYLOAD_TOO_LARGE),
            (long, false, StatusCode::PAYLOAD_TOO_LARGE),
            (vec![0xff, 0xfe], false, StatusCode::BAD_REQUEST),
        ] {
            assert_eq!(hook(&token, body, too_large).await.0, want);
            let fired: Option<i64> = st
                .sched
                .db()
                .call(|c| Ok(c.query_row("SELECT last_fired_ms FROM routines", [], |r| r.get(0))?))
                .await
                .unwrap();
            assert_eq!(fired, None, "a rejected call does not use the slot");
        }
        assert_eq!(
            hook("wrong", vec![], true).await.0,
            StatusCode::UNAUTHORIZED,
            "token first"
        );
    }

    #[tokio::test]
    async fn routines_api_with_webhook() {
        let (app, st, _d) = app();
        let a = agent_id(&app, "heimdall").await;
        let (s, r) = call(&app, "POST", "/routines", json!({"name": "check", "cron": "0 7 * * *", "task_title": "Check the media server", "assignee_agent_id": a})).await;
        assert_eq!(s, StatusCode::CREATED, "{r}");
        let id = r["id"].as_str().unwrap().to_owned();
        assert_eq!(r["webhook"], false, "webhooks are off by default");
        assert_eq!(r["enabled"], false, "new routines start switched off");
        assert_eq!(
            call(
                &app,
                "POST",
                "/routines",
                json!({"name": "x", "cron": "nope", "task_title": "t"})
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let (s, fired) = call(&app, "POST", &format!("/routines/{id}/fire"), json!(null)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(fired["task_id"].is_string());
        assert_eq!(queued(&st).await, 1);
        let hook = |token: &str| {
            let req = Request::builder()
                .method("POST")
                .uri(format!("/internal/routines/{id}/webhook"))
                .header("x-hyperhq-token", token)
                .body(Body::empty())
                .unwrap();
            app.clone().oneshot(req)
        };
        assert_eq!(
            hook("anything").await.unwrap().status(),
            StatusCode::UNAUTHORIZED,
            "no webhook yet"
        );
        let (_, w) = call(&app, "POST", &format!("/routines/{id}/webhook"), json!(null)).await;
        let token = w["token"].as_str().unwrap().to_owned();
        assert_eq!(
            hook(&token).await.unwrap().status(),
            StatusCode::UNAUTHORIZED,
            "a disabled routine's webhook does nothing"
        );
        let (s, _) = call(&app, "PATCH", &format!("/routines/{id}"), json!({"enabled": true})).await;
        assert!(s.is_success());
        assert_eq!(hook("wrong").await.unwrap().status(), StatusCode::UNAUTHORIZED);
        let resp = hook(&token).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "fired by hand a moment ago: too soon"
        );
        st.sched
            .db()
            .call(|c| Ok(c.execute("UPDATE routines SET last_fired_ms=0", [])?))
            .await
            .unwrap();
        let resp = hook(&token).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["skipped"], true, "overlap skip: the first task is still open");
    }

    #[tokio::test]
    async fn tasks_for_people_land_in_their_inbox() {
        let (app, _st, _d) = app();
        member(&app, "bea", "member").await;
        member(&app, "cem", "member").await;
        let (s, _) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "t", "assignee_user_id": "stranger"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "t", "assignee_user_id": "bea", "assignee_agent_id": "x"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "one assignee");
        let (s, t) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "Sign the contract", "assignee_user_id": "bea", "due_ms": 1}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(t["assignee_user_id"], "bea");
        let (_, bea) = call_as(&app, Some(("bea", false)), "GET", "/inbox", json!(null)).await;
        assert_eq!(bea[0]["kind"], "task_assigned");
        let (_, cem) = call_as(&app, Some(("cem", false)), "GET", "/inbox", json!(null)).await;
        assert_eq!(cem, json!([]), "the inbox is personal");
        let a = agent_id(&app, "a").await;
        let (_, t2) = call(
            &app,
            "PATCH",
            &format!("/tasks/{}", t["id"].as_str().unwrap()),
            json!({"assignee_agent_id": a}),
        )
        .await;
        assert_eq!(
            (t2["assignee_user_id"].clone(), t2["assignee_agent_id"].clone()),
            (json!(null), json!(a))
        );
        let (_, bea) = call_as(&app, Some(("bea", false)), "GET", "/inbox", json!(null)).await;
        assert_eq!(bea, json!([]), "reassigned: the notice goes");
        // Notices can be dismissed by their person only.
        call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "Read this", "assignee_user_id": "bea"}),
        )
        .await;
        let (_, bea) = call_as(&app, Some(("bea", false)), "GET", "/inbox", json!(null)).await;
        let item = format!("/inbox/{}/dismiss", bea[0]["id"].as_str().unwrap());
        assert_eq!(
            call_as(&app, Some(("cem", false)), "POST", &item, json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call_as(&app, Some(("bea", false)), "POST", &item, json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
        let (_, bea) = call_as(&app, Some(("bea", false)), "GET", "/inbox", json!(null)).await;
        assert_eq!(bea, json!([]));
    }

    async fn department(app: &Router, name: &str) -> String {
        let (s, d) = call(app, "POST", "/departments", json!({"name": name})).await;
        assert_eq!(s, StatusCode::CREATED, "{d}");
        d["id"].as_str().unwrap().to_owned()
    }

    async fn one_department(app: &Router, id: &str) -> serde_json::Value {
        let (_, all) = call(app, "GET", "/departments", json!(null)).await;
        all.as_array().unwrap().iter().find(|d| d["id"] == id).unwrap().clone()
    }

    #[tokio::test]
    async fn a_new_agent_starts_in_the_named_department() {
        let (app, _st, _d) = app();
        let ops = department(&app, "Ops").await;
        let md = "---\nname: pasted\nmodel: m\n---\np";
        for (uri, body) in [
            ("/agents", json!({"name": "plain", "model": "m", "prompt": "p"})),
            ("/agents/import", json!({"agent_md": md})),
        ] {
            let mut unknown = body.clone();
            unknown["department_id"] = json!("nope");
            assert_eq!(call(&app, "POST", uri, unknown).await.0, StatusCode::NOT_FOUND);
            let mut named = body;
            named["department_id"] = json!(ops);
            let (s, a) = call(&app, "POST", uri, named).await;
            assert_eq!(s, StatusCode::CREATED, "{a}");
            assert_eq!(a["department_id"], ops.as_str());
        }
        // Without one it is still the creator's department, here the first.
        let id = agent_id(&app, "default").await;
        let (_, a) = call(&app, "GET", &format!("/agents/{id}"), json!(null)).await;
        assert_ne!(a["department_id"], ops.as_str());
    }

    #[tokio::test]
    async fn departments_crud_members_and_me() {
        let (app, _st, _d) = app();
        member(&app, "lea", "member").await;
        member(&app, "max", "member").await;
        let lea = Some(("lea", false));
        // Everyone starts in General; only admins create departments and name leads.
        let (_, me) = call_as(&app, lea, "GET", "/me", json!(null)).await;
        assert_eq!(
            (me["departments"].clone(), me["leads"].clone()),
            (json!(["general"]), json!([]))
        );
        let (s, _) = call_as(&app, lea, "POST", "/departments", json!({"name": "Ops"})).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let ops = department(&app, "Ops").await;
        assert_eq!(
            call(&app, "POST", "/departments", json!({"name": "Ops"})).await.0,
            StatusCode::BAD_REQUEST
        );
        let uri = format!("/departments/{ops}");
        assert_eq!(
            call_as(&app, lea, "PATCH", &uri, json!({"description": "x"})).await.0,
            StatusCode::FORBIDDEN
        );
        let (s, d) = call(&app, "PATCH", &uri, json!({"lead_user_id": "lea"})).await;
        assert_eq!((s, d["lead_user_id"].clone()), (StatusCode::OK, json!("lea")));
        // The lead runs the department, but does not pick its lead.
        let (s, d) = call_as(
            &app,
            lea,
            "PATCH",
            &uri,
            json!({"name": "Operations", "description": "x"}),
        )
        .await;
        assert_eq!((s, d["name"].clone()), (StatusCode::OK, json!("Operations")));
        assert_eq!(
            call_as(&app, lea, "PATCH", &uri, json!({"lead_user_id": "max"}))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        // Nor how many runs it may hold at once: that is the admins' call. 0 lifts the limit.
        assert_eq!(
            call_as(&app, lea, "PATCH", &uri, json!({"run_limit": 2})).await.0,
            StatusCode::FORBIDDEN
        );
        let (_, d) = call(&app, "PATCH", &uri, json!({"run_limit": 2})).await;
        assert_eq!(d["run_limit"], 2);
        let (_, d) = call(&app, "PATCH", &uri, json!({"run_limit": 0})).await;
        assert_eq!(d["run_limit"], json!(null));
        assert_eq!(
            call(&app, "PATCH", &uri, json!({"run_limit": -1})).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call_as(&app, lea, "PUT", &format!("{uri}/members/max"), json!(null))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call_as(&app, lea, "PUT", &format!("{uri}/members/nobody"), json!(null))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call_as(
                &app,
                Some(("max", false)),
                "PUT",
                &format!("{uri}/members/lea"),
                json!(null)
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let d = one_department(&app, &ops).await;
        assert_eq!(d["members"], json!(["max"]));
        let (_, me) = call_as(&app, lea, "GET", "/me", json!(null)).await;
        assert_eq!(me["leads"], json!([ops]));
        let (_, me) = call_as(&app, Some(("max", false)), "GET", "/me", json!(null)).await;
        // Two departments; which was joined first is not the point here (same millisecond in tests).
        assert_eq!(me["departments"].as_array().unwrap().len(), 2);
        assert_eq!(
            call_as(&app, lea, "DELETE", &format!("{uri}/members/max"), json!(null))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        // A removed member leaves their departments and their lead role.
        assert_eq!(
            call(&app, "DELETE", "/members/lea", json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
        let d = one_department(&app, &ops).await;
        assert_eq!(d["lead_user_id"], json!(null));
        assert_eq!(
            call(&app, "PATCH", "/departments/nope", json!({"name": "x"})).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn merging_and_deleting_departments() {
        let (app, _st, _d) = app();
        let ops = department(&app, "Ops").await;
        let a = agent_id(&app, "a").await;
        assert_eq!(
            call(&app, "PATCH", &format!("/agents/{a}"), json!({"department_id": ops}))
                .await
                .0,
            StatusCode::OK
        );
        let (s, e) = call(&app, "DELETE", &format!("/departments/{ops}"), json!(null)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(e["error"].as_str().unwrap().contains("1 agents"), "{e}");
        let merge = |into: &str| json!({"into": into});
        assert_eq!(
            call(&app, "POST", &format!("/departments/{ops}/merge"), merge(&ops))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "POST", &format!("/departments/{ops}/merge"), merge("nope"))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "POST", &format!("/departments/{ops}/merge"), merge("general"))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        let (_, agent) = call(&app, "GET", &format!("/agents/{a}"), json!(null)).await;
        assert_eq!(agent["department_id"], "general");
        let (s, e) = call(&app, "DELETE", "/departments/general", json!(null)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(e["error"].as_str().unwrap().contains("last department"), "{e}");
    }

    #[tokio::test]
    async fn moving_an_agent_checks_reports_to_and_owners_move_their_own() {
        let (app, st, _d) = app();
        let ops = department(&app, "Ops").await;
        let boss = agent_id(&app, "boss").await;
        let (s, a) = call(
            &app,
            "POST",
            "/agents/import",
            json!({"agent_md": "---\nname: worker\nmodel: m\nreports_to: boss\n---\np"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{a}");
        let worker = a["id"].as_str().unwrap().to_owned();
        let (s, e) = call(
            &app,
            "PATCH",
            &format!("/agents/{worker}"),
            json!({"department_id": ops}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(e["error"].as_str().unwrap().contains("Ops"), "{e}");
        assert_eq!(
            call(
                &app,
                "PATCH",
                &format!("/agents/{worker}"),
                json!({"department_id": "nope"})
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        // The boss moves first; the lead of a department may report anywhere.
        assert_eq!(
            call(&app, "PATCH", &format!("/agents/{boss}"), json!({"department_id": ops}))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            call(
                &app,
                "PATCH",
                &format!("/agents/{worker}"),
                json!({"department_id": ops})
            )
            .await
            .0,
            StatusCode::OK
        );
        // A personal agent: its person picks among their own departments, nobody else's.
        member(&app, "max", "member").await;
        let b = boss.clone();
        st.sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE agents SET owner_user_id='max' WHERE id=?1", [b])?))
            .await
            .unwrap();
        let max = Some(("max", false));
        assert_eq!(
            call_as(
                &app,
                max,
                "PATCH",
                &format!("/agents/{boss}"),
                json!({"department_id": "general"})
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            call_as(
                &app,
                max,
                "PATCH",
                &format!("/agents/{boss}"),
                json!({"department_id": ops})
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_as(&app, max, "PATCH", &format!("/agents/{boss}"), json!({"paused": true}))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn a_lead_manages_the_departments_projects_and_routines() {
        let (app, _st, _d) = app();
        member(&app, "lea", "member").await;
        let lea = Some(("lea", false));
        let ops = department(&app, "Ops").await;
        call(
            &app,
            "PATCH",
            &format!("/departments/{ops}"),
            json!({"lead_user_id": "lea"}),
        )
        .await;
        let (_, p) = call(
            &app,
            "POST",
            "/projects",
            json!({"name": "infra", "department_id": ops}),
        )
        .await;
        let (_, q) = call(&app, "POST", "/projects", json!({"name": "site"})).await;
        assert_eq!(
            (p["department_id"].clone(), q["department_id"].clone()),
            (json!(ops), json!("general"))
        );
        let patch = json!({"description": "d"});
        assert_eq!(
            call_as(
                &app,
                lea,
                "PATCH",
                &format!("/projects/{}", p["id"].as_str().unwrap()),
                patch.clone()
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            call_as(
                &app,
                lea,
                "PATCH",
                &format!("/projects/{}", q["id"].as_str().unwrap()),
                patch
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        // Routines: in the lead's department only; moving one out needs the right over there too.
        let routine = |d: &str| json!({"name": format!("r-{d}"), "task_title": "t", "department_id": d});
        let (s, r) = call_as(&app, lea, "POST", "/routines", routine(&ops)).await;
        assert_eq!((s, r["department_id"].clone()), (StatusCode::CREATED, json!(ops)));
        assert_eq!(
            call_as(&app, lea, "POST", "/routines", routine("general")).await.0,
            StatusCode::FORBIDDEN
        );
        let uri = format!("/routines/{}", r["id"].as_str().unwrap());
        assert_eq!(
            call_as(&app, lea, "PATCH", &uri, json!({"task_title": "u"})).await.0,
            StatusCode::OK
        );
        assert_eq!(
            call_as(&app, lea, "PATCH", &uri, json!({"department_id": "general"}))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        // A routine without one lands in its creator's department, and its tasks in the routine's.
        let (_, g) = call(&app, "POST", "/routines", json!({"name": "g", "task_title": "t"})).await;
        assert_eq!(g["department_id"], "general");
        let (_, fired) = call(&app, "POST", &format!("{uri}/fire"), json!(null)).await;
        let (_, t) = call(
            &app,
            "GET",
            &format!("/tasks/{}", fired["task_id"].as_str().unwrap()),
            json!(null),
        )
        .await;
        assert_eq!(t["task"]["department_id"], json!(ops));
        assert_eq!(
            call_as(&app, lea, "DELETE", &uri, json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
    }

    async fn inbox_kinds(app: &Router, user: &str) -> Vec<String> {
        let (_, items) = call_as(app, Some((user, false)), "GET", "/inbox", json!(null)).await;
        items
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["kind"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn handover_moves_the_task_into_the_other_inbox() {
        let (app, st, _d) = app();
        member(&app, "lea", "member").await;
        member(&app, "max", "member").await;
        let ops = department(&app, "Ops").await;
        let a = agent_id(&app, "a").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "site"})).await;
        let (_, t) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "Provision", "assignee_agent_id": a, "project_id": p["id"]}),
        )
        .await;
        let id = t["id"].as_str().unwrap().to_owned();
        assert_eq!(
            (t["department_id"].clone(), t["triage"].clone()),
            (json!("general"), json!(false))
        );
        let uri = format!("/tasks/{id}/handover");
        // Not to itself, not to nowhere.
        assert_eq!(
            call(&app, "POST", &uri, json!({"department_id": "general"})).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            call(&app, "POST", &uri, json!({"department_id": "nope"})).await.0,
            StatusCode::BAD_REQUEST
        );
        // Nobody leads Ops yet: the card is shared.
        let (s, t) = call_as(&app, Some(("max", false)), "POST", &uri, json!({"department_id": ops})).await;
        assert_eq!(s, StatusCode::OK, "{t}");
        assert_eq!(t["department_id"], json!(ops));
        assert_eq!(
            (
                t["triage"].clone(),
                t["assignee_agent_id"].clone(),
                t["project_id"].clone()
            ),
            (json!(true), json!(null), json!(null))
        );
        assert!(inbox_kinds(&app, "max").await.contains(&"handover".to_owned()));
        let (_, full) = call(&app, "GET", &format!("/tasks/{id}"), json!(null)).await;
        let last = full["comments"].as_array().unwrap().last().unwrap()["body"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(last, "Handed over from General to Ops by max.");
        // With a person leading the target, the card is theirs.
        call(&app, "PATCH", "/departments/general", json!({"lead_user_id": "lea"})).await;
        let (s, _) = call(&app, "POST", &uri, json!({"department_id": "general"})).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(inbox_kinds(&app, "lea").await, ["handover"]);
        // Assigning it takes it out of the inbox and resolves the cards.
        let (_, t) = call_as(
            &app,
            Some(("lea", false)),
            "PATCH",
            &format!("/tasks/{id}"),
            json!({"assignee_user_id": "max"}),
        )
        .await;
        assert_eq!(t["triage"], false);
        assert_eq!(inbox_kinds(&app, "lea").await, Vec::<String>::new());
        // An agent leading the target is woken on the task instead.
        call(
            &app,
            "PATCH",
            &format!("/departments/{ops}"),
            json!({"lead_agent_id": a}),
        )
        .await;
        assert_eq!(
            call(&app, "POST", &uri, json!({"department_id": ops})).await.0,
            StatusCode::OK
        );
        let i = id.clone();
        let triggers: Vec<String> = st
            .sched
            .db()
            .call(move |c| {
                Ok(store::runs_for_task(c, &i)?
                    .into_iter()
                    .filter(|r| r.status == "queued")
                    .map(|r| r.trigger)
                    .collect())
            })
            .await
            .unwrap();
        assert_eq!(triggers, ["triage"]);
        // Finished work stays where it is.
        call(&app, "PATCH", &format!("/tasks/{id}"), json!({"status": "done"})).await;
        assert_eq!(
            call(&app, "POST", &uri, json!({"department_id": "general"})).await.0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn handover_keeps_a_project_of_the_target_department() {
        let (app, _st, _d) = app();
        let ops = department(&app, "Ops").await;
        let (_, p) = call(
            &app,
            "POST",
            "/projects",
            json!({"name": "infra", "department_id": ops}),
        )
        .await;
        // A task in an Ops project, but named for General.
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "t", "project_id": p["id"]})).await;
        assert_eq!(t["department_id"], json!(ops));
        let id = t["id"].as_str().unwrap();
        call(
            &app,
            "POST",
            &format!("/tasks/{id}/handover"),
            json!({"department_id": "general"}),
        )
        .await;
        let (_, t) = call(
            &app,
            "POST",
            &format!("/tasks/{id}/handover"),
            json!({"department_id": ops}),
        )
        .await;
        assert_eq!(t["project_id"], json!(null), "cleared on the way out, not restored");
        call(&app, "PATCH", &format!("/tasks/{id}"), json!({"project_id": p["id"]})).await;
        let (_, t) = call(
            &app,
            "POST",
            &format!("/tasks/{id}/handover"),
            json!({"department_id": "general"}),
        )
        .await;
        assert_eq!(t["project_id"], json!(null));
    }

    #[tokio::test]
    async fn a_task_named_for_a_foreign_department_lands_untriaged() {
        let (app, _st, _d) = app();
        member(&app, "max", "member").await;
        let max = Some(("max", false));
        let ops = department(&app, "Ops").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "site"})).await;
        // Own department, named or not: an ordinary unassigned task.
        let (_, t) = call_as(&app, max, "POST", "/tasks", json!({"title": "a"})).await;
        assert_eq!(
            (t["department_id"].clone(), t["triage"].clone()),
            (json!("general"), json!(false))
        );
        let (_, t) = call_as(
            &app,
            max,
            "POST",
            "/tasks",
            json!({"title": "b", "department_id": "general"}),
        )
        .await;
        assert_eq!(t["triage"], false);
        // Another department: its inbox, and a project of the sender's department stays behind.
        let (s, t) = call_as(
            &app,
            max,
            "POST",
            "/tasks",
            json!({"title": "c", "department_id": ops, "project_id": p["id"]}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{t}");
        assert_eq!(
            (t["department_id"].clone(), t["triage"].clone(), t["project_id"].clone()),
            (json!(ops), json!(true), json!(null))
        );
        assert!(inbox_kinds(&app, "max").await.contains(&"handover".to_owned()));
        // With an assignee there is nothing to triage.
        let a = agent_id(&app, "a").await;
        let (_, t) = call_as(
            &app,
            max,
            "POST",
            "/tasks",
            json!({"title": "d", "department_id": ops, "assignee_agent_id": a}),
        )
        .await;
        assert_eq!(t["triage"], false);
        let (s, _) = call_as(
            &app,
            max,
            "POST",
            "/tasks",
            json!({"title": "e", "department_id": "nope"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // No department named: the task follows its agent assignee, and can still be handed over.
        call(&app, "PATCH", &format!("/agents/{a}"), json!({"department_id": ops})).await;
        let (_, t) = call_as(
            &app,
            max,
            "POST",
            "/tasks",
            json!({"title": "g", "assignee_agent_id": a}),
        )
        .await;
        assert_eq!(
            (t["department_id"].clone(), t["triage"].clone()),
            (json!(ops), json!(false))
        );
        let uri = format!("/tasks/{}/handover", t["id"].as_str().unwrap());
        let (s, t) = call(&app, "POST", &uri, json!({"department_id": "general"})).await;
        assert_eq!(
            (s, t["department_id"].clone(), t["triage"].clone()),
            (StatusCode::OK, json!("general"), json!(true))
        );
        // A person in no department: the oldest one takes their tasks.
        call(&app, "DELETE", "/departments/general/members/max", json!(null)).await;
        let (_, t) = call_as(&app, max, "POST", "/tasks", json!({"title": "f"})).await;
        assert_eq!(
            (t["department_id"].clone(), t["triage"].clone()),
            (json!("general"), json!(false))
        );
    }

    #[tokio::test]
    async fn moving_a_project_takes_open_tasks_along() {
        let (app, _st, _d) = app();
        member(&app, "max", "admin").await;
        let ops = department(&app, "Ops").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "site"})).await;
        let task = |title: &'static str| {
            let (app, pid) = (app.clone(), p["id"].clone());
            async move {
                call(&app, "POST", "/tasks", json!({"title": title, "project_id": pid}))
                    .await
                    .1["id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            }
        };
        let (open, done) = (task("open").await, task("done").await);
        call(&app, "PATCH", &format!("/tasks/{done}"), json!({"status": "done"})).await;
        let uri = format!("/projects/{}", p["id"].as_str().unwrap());
        assert_eq!(
            call(&app, "PATCH", &uri, json!({"department_id": "nope"})).await.0,
            StatusCode::BAD_REQUEST
        );
        let (s, moved) = call(&app, "PATCH", &uri, json!({"department_id": ops})).await;
        assert_eq!((s, moved["department_id"].clone()), (StatusCode::OK, json!(ops)));
        let dept = |id: String| {
            let app = app.clone();
            async move { call(&app, "GET", &format!("/tasks/{id}"), json!(null)).await.1["task"]["department_id"].clone() }
        };
        assert_eq!(dept(open).await, json!(ops));
        assert_eq!(dept(done).await, json!("general"), "cost history stays put");
    }

    #[tokio::test]
    async fn a_leads_routine_needs_the_rights_to_create_its_task() {
        let (app, st, _d) = app();
        member(&app, "lea", "member").await;
        member(&app, "max", "member").await;
        let lea = Some(("lea", false));
        let ops = department(&app, "Ops").await;
        call(
            &app,
            "PATCH",
            &format!("/departments/{ops}"),
            json!({"lead_user_id": "lea"}),
        )
        .await;
        // A project where Lea may only read, and Max's personal agent.
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "site"})).await;
        let pid = p["id"].as_str().unwrap();
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/lea"),
            json!({"right": "read"}),
        )
        .await;
        let a = agent_id(&app, "a").await;
        let a2 = a.clone();
        st.sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE agents SET owner_user_id='max' WHERE id=?1", [a2])?))
            .await
            .unwrap();
        let routine = |extra: serde_json::Value| {
            let mut r = json!({"name": "r", "task_title": "t", "department_id": ops});
            r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            r
        };
        assert_eq!(
            call_as(&app, lea, "POST", "/routines", routine(json!({"project_id": pid})))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_as(&app, lea, "POST", "/routines", routine(json!({"assignee_agent_id": a})))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let (s, r) = call_as(&app, lea, "POST", "/routines", routine(json!({}))).await;
        assert_eq!(s, StatusCode::CREATED);
        let uri = format!("/routines/{}", r["id"].as_str().unwrap());
        assert_eq!(
            call_as(&app, lea, "PATCH", &uri, json!({"project_id": pid})).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call_as(&app, lea, "PATCH", &uri, json!({"assignee_agent_id": a}))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn inbox_tasks_stay_consistent_when_things_change_around_them() {
        let (app, st, _d) = app();
        member(&app, "lea", "member").await;
        let ops = department(&app, "Ops").await;
        let dev = department(&app, "Dev").await;
        call(
            &app,
            "PATCH",
            &format!("/departments/{ops}"),
            json!({"lead_user_id": "lea"}),
        )
        .await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "site"})).await;
        let task = |d: String| {
            let app = app.clone();
            async move {
                call(&app, "POST", "/tasks", json!({"title": "t", "department_id": d}))
                    .await
                    .1["id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            }
        };
        // A project of another department is not a way around handover.
        let t = task(ops.clone()).await;
        let (s, e) = call(&app, "PATCH", &format!("/tasks/{t}"), json!({"project_id": p["id"]})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
        // A cancelled inbox task leaves the inbox, and the lead's card with it.
        assert_eq!(inbox_kinds(&app, "lea").await, ["handover"]);
        let (_, done) = call(&app, "PATCH", &format!("/tasks/{t}"), json!({"status": "cancelled"})).await;
        assert_eq!(done["triage"], false);
        assert_eq!(inbox_kinds(&app, "lea").await, Vec::<String>::new());
        // Merging a department hands its inbox to the other one's lead: here an agent, woken on the task.
        let a = agent_id(&app, "a").await;
        call(
            &app,
            "PATCH",
            &format!("/departments/{dev}"),
            json!({"lead_agent_id": a}),
        )
        .await;
        let (s, e) = call(
            &app,
            "PATCH",
            &format!("/departments/{ops}"),
            json!({"lead_agent_id": a}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "one department per lead agent: {e}");
        let t = task(ops.clone()).await;
        assert_eq!(inbox_kinds(&app, "lea").await, ["handover"]);
        assert_eq!(
            call(&app, "POST", &format!("/departments/{ops}/merge"), json!({"into": dev}))
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(inbox_kinds(&app, "lea").await, Vec::<String>::new());
        let triggers: Vec<String> = st
            .sched
            .db()
            .call(move |c| Ok(store::runs_for_task(c, &t)?.into_iter().map(|r| r.trigger).collect()))
            .await
            .unwrap();
        assert_eq!(triggers, ["triage"]);
    }

    #[tokio::test]
    async fn an_archived_project_takes_nothing_new() {
        let (app, _st, _d) = app();
        member(&app, "m", "member").await;
        let m = Some(("m", false));
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        let (s, _) = call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/m"),
            json!({"right": "manage"}),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "old", "project_id": pid})).await;
        let (_, loose) = call(&app, "POST", "/tasks", json!({"title": "loose"})).await;
        let routine = json!({"name": "r", "task_title": "x", "project_id": pid, "enabled": true});
        let (s, r) = call(&app, "POST", "/routines", routine).await;
        assert_eq!((s, r["enabled"].clone()), (StatusCode::CREATED, json!(true)), "{r}");
        let rid = r["id"].as_str().unwrap().to_owned();
        let archive = format!("/projects/{pid}/archive");

        for method in ["POST", "DELETE"] {
            assert_eq!(
                call_as(&app, m, method, &archive, json!(null)).await.0,
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            call(&app, "POST", "/projects/nope/archive", json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            call(&app, "POST", &archive, json!(null)).await.0,
            StatusCode::NO_CONTENT
        );

        let (_, all) = call(&app, "GET", "/projects", json!(null)).await;
        assert!(all[0]["archived_ms"].is_i64(), "{all}");
        let new = json!({"title": "new", "project_id": pid});
        assert_eq!(
            call(&app, "POST", "/tasks", new.clone()).await.0,
            StatusCode::BAD_REQUEST
        );
        let uri = format!("/tasks/{}", loose["id"].as_str().unwrap());
        assert_eq!(
            call(&app, "PATCH", &uri, json!({"project_id": pid})).await.0,
            StatusCode::BAD_REQUEST
        );
        // Running work can still be finished: sub-tasks of its own tasks.
        let (s, sub) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "sub", "parent_task_id": t["id"]}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{sub}");
        let second = json!({"name": "r2", "task_title": "x", "project_id": pid});
        assert_eq!(call(&app, "POST", "/routines", second).await.0, StatusCode::BAD_REQUEST);
        let (_, list) = call(&app, "GET", "/routines", json!(null)).await;
        assert_eq!(list[0]["enabled"], false, "{list}");
        let uri = format!("/routines/{rid}");
        assert_eq!(
            call(&app, "PATCH", &uri, json!({"enabled": true})).await.0,
            StatusCode::BAD_REQUEST
        );
        let (s, e) = call(&app, "POST", &format!("{uri}/fire"), json!(null)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");

        assert_eq!(
            call(&app, "DELETE", &archive, json!(null)).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(call(&app, "POST", "/tasks", new).await.0, StatusCode::CREATED);
        let (_, list) = call(&app, "GET", "/routines", json!(null)).await;
        assert_eq!(list[0]["enabled"], false, "unarchiving leaves routines paused");
    }

    #[tokio::test]
    async fn only_a_company_admin_removes_a_project() {
        let (app, st, _d) = app();
        member(&app, "m", "member").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        call(
            &app,
            "PUT",
            &format!("/projects/{pid}/rights/m"),
            json!({"right": "manage"}),
        )
        .await;
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "t", "project_id": pid})).await;
        let tid = t["id"].as_str().unwrap().to_owned();
        // A result kept from a cleaned task folder.
        let layout = st.sched.layout();
        let kept = layout.project_results(&pid).join(&tid);
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(kept.join("out.md"), "done").unwrap();
        let uri = format!("/projects/{pid}?contents=keep");

        let m = Some(("m", false));
        assert_eq!(
            call_as(&app, m, "DELETE", &uri, json!(null)).await.0,
            StatusCode::FORBIDDEN
        );
        let bare = format!("/projects/{pid}");
        assert_eq!(
            call(&app, "DELETE", &bare, json!(null)).await.0,
            StatusCode::BAD_REQUEST
        );
        let unknown = "/projects/nope?contents=keep";
        assert_eq!(
            call(&app, "DELETE", unknown, json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(call(&app, "DELETE", &uri, json!(null)).await.0, StatusCode::NO_CONTENT);

        assert_eq!(call(&app, "GET", &bare, json!(null)).await.0, StatusCode::NOT_FOUND);
        let (_, after) = call(&app, "GET", &format!("/tasks/{tid}"), json!(null)).await;
        assert!(after["task"]["project_id"].is_null(), "{after}");
        assert!(layout.project_results("_none").join(&tid).join("out.md").is_file());
    }

    #[tokio::test]
    async fn deleting_everything_removes_the_task_files_and_nothing_outside() {
        let (app, st, _d) = app();
        // Temporary directories share a parent with the test's data, so use the repository.
        let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        std::fs::write(outside.path().join("keep.txt"), "mine").unwrap();
        let body = json!({"name": "infra", "folder": outside.path().to_str().unwrap()});
        let (s, p) = call(&app, "POST", "/projects", body).await;
        assert_eq!(s, StatusCode::CREATED, "{p}");
        let pid = p["id"].as_str().unwrap().to_owned();
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "t", "project_id": pid})).await;
        let tid = t["id"].as_str().unwrap().to_owned();
        let layout = st.sched.layout();
        let dirs = [
            layout.task_dir(&tid),
            layout.company_dir.join("staging").join(&tid),
            layout.project_results(&pid).join(&tid),
            layout.company_dir.join("repos").join(format!("{pid}.git")),
            // Files people attached to the task.
            crate::worker::files::dir(&layout, &tid),
        ];
        for d in &dirs {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("f"), "x").unwrap();
        }
        // The task folder links the project folder, as a run leaves it.
        std::os::unix::fs::symlink(outside.path(), dirs[0].join("project")).unwrap();
        // Its own clone borrows the repository's objects; that must not keep the repository.
        borrow_objects(&layout, &tid, &pid);

        let uri = format!("/projects/{pid}?contents=delete");
        assert_eq!(call(&app, "DELETE", &uri, json!(null)).await.0, StatusCode::NO_CONTENT);
        assert_eq!(
            call(&app, "GET", &format!("/tasks/{tid}"), json!(null)).await.0,
            StatusCode::NOT_FOUND
        );
        for d in &dirs {
            assert!(!d.exists(), "{}", d.display());
        }
        assert!(!layout.company_dir.join("projects").join(&pid).exists());
        assert!(outside.path().join("keep.txt").is_file());
    }

    /// A task's clone as `Layout::prepare` leaves it: its objects come from the project's bare clone.
    fn borrow_objects(layout: &crate::worker::workspace::Layout, task: &str, project: &str) {
        let info = layout.task_dir(task).join("repo/.git/objects/info");
        std::fs::create_dir_all(&info).unwrap();
        let objects = layout.company_dir.join("repos").join(format!("{project}.git/objects"));
        std::fs::write(info.join("alternates"), format!("{}\n", objects.display())).unwrap();
    }

    #[tokio::test]
    async fn deleting_everything_spares_what_a_task_moved_elsewhere_still_needs() {
        let (app, st, _d) = app();
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "stays", "project_id": pid})).await;
        let stays = t["id"].as_str().unwrap().to_owned();
        // Worked on in the project, then moved out: its results and its clone stayed behind.
        let (_, t) = call(&app, "POST", "/tasks", json!({"title": "moved"})).await;
        let moved = t["id"].as_str().unwrap().to_owned();
        let layout = st.sched.layout();
        for task in [&stays, &moved] {
            let results = layout.project_results(&pid).join(task);
            std::fs::create_dir_all(&results).unwrap();
            std::fs::write(results.join("out.md"), "done").unwrap();
        }
        let bare = layout.company_dir.join("repos").join(format!("{pid}.git"));
        std::fs::create_dir_all(bare.join("objects")).unwrap();
        borrow_objects(&layout, &moved, &pid);

        let uri = format!("/projects/{pid}?contents=delete");
        assert_eq!(call(&app, "DELETE", &uri, json!(null)).await.0, StatusCode::NO_CONTENT);

        assert!(
            layout.project_results(&pid).join(&moved).join("out.md").is_file(),
            "results"
        );
        assert!(!layout.project_results(&pid).join(&stays).exists());
        assert!(bare.join("objects").is_dir(), "repository");
    }

    #[tokio::test]
    async fn deleting_everything_queues_the_parent_that_was_waiting() {
        let (app, st, _d) = app();
        let a = agent_id(&app, "a").await;
        let (_, p) = call(&app, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        let (_, parent) = call(
            &app,
            "POST",
            "/tasks",
            json!({"title": "parent", "assignee_agent_id": a}),
        )
        .await;
        let child = json!({"title": "child", "parent_task_id": parent["id"], "project_id": pid});
        let (s, c) = call(&app, "POST", "/tasks", child).await;
        assert_eq!(s, StatusCode::CREATED, "{c}");
        // The parent's first run is over; it waits for its sub-task.
        st.sched
            .db()
            .call(|c| Ok(c.execute("UPDATE runs SET status='finished'", [])?))
            .await
            .unwrap();
        let uri = format!("/projects/{pid}?contents=delete");
        assert_eq!(call(&app, "DELETE", &uri, json!(null)).await.0, StatusCode::NO_CONTENT);
        let triggers: Vec<String> = st
            .sched
            .db()
            .call(|c| {
                let mut q = c.prepare("SELECT trigger FROM runs WHERE status='queued'")?;
                Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(triggers, ["children_done"]);
    }
}
