//! The System inbox of instance admins: notices about the instance itself, and claude CLI updates
//! (daily version check, one-click install with the probe, rollback). Never installs on its own.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cli;
use crate::db::now_ms;
use crate::front::{FrontState, csrf_ok, current_user, error};
use crate::notify::{Message, deliver};

/// What the front knows beyond the database: the last version check and the running install.
#[derive(Default)]
pub struct SystemState {
    check: Mutex<Check>,
    job: Mutex<Option<Job>>,
}

#[derive(Default, Clone, Serialize)]
struct Check {
    latest: Option<String>,
    checked_ms: Option<i64>,
    error: Option<String>,
}

#[derive(Clone, Serialize)]
struct Job {
    version: String,
    /// `running`, `ok` or `failed`.
    state: &'static str,
    error: Option<String>,
    started_ms: i64,
}

const CHECK_EVERY: Duration = Duration::from_secs(24 * 3600);

/// Checks at start and then daily.
pub async fn check_loop(st: Arc<FrontState>) {
    if st.cfg.cli_latest.trim().is_empty() {
        return;
    }
    loop {
        if let Err(e) = check(&st).await {
            tracing::warn!("claude CLI version check: {e:#}");
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

/// Asks for the newest version; a newer one than the active managed version becomes a notice and
/// one message to each instance admin.
pub async fn check(st: &FrontState) -> anyhow::Result<()> {
    let res = cli::latest(&st.cfg).await;
    {
        let mut c = st.system.check.lock().unwrap();
        c.checked_ms = Some(now_ms());
        match &res {
            Ok(v) => (c.latest, c.error) = (v.clone(), None),
            Err(e) => c.error = Some(format!("{e:#}")),
        }
    }
    let Some(latest) = res? else { return Ok(()) };
    let created = st.db.call(move |c| update_notice(c, &latest)).await?;
    if let Some(title) = created {
        tell_admins(st, &title).await?;
    }
    Ok(())
}

/// Creates the notice for `latest` if it is news; returns its title then.
fn update_notice(c: &mut Connection, latest: &str) -> anyhow::Result<Option<String>> {
    // Without a managed version there is nothing to update (fresh instance, or a foreign
    // `claude_bin`); the System view still offers the install.
    let Some(active) = cli::active_version(c)? else {
        return Ok(None);
    };
    let known: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM cli_versions WHERE version=?1 AND status IN ('active', 'previous', 'failed'))",
        [latest],
        |r| r.get(0),
    )?;
    if known || !cli::newer(latest, &active) {
        return Ok(None);
    }
    let title = format!("Claude CLI {latest} is available");
    let tx = c.transaction()?;
    let added = tx.execute(
        "INSERT OR IGNORE INTO system_notices(key, kind, title, body, created_ms) VALUES(?1, 'cli_update', ?2, ?3, ?4)",
        params![
            format!("cli_update:{latest}"),
            title,
            format!("Active: {active}. New models need a newer CLI. It is tested with a short run before it goes live; the current one stays for rollback."),
            now_ms()
        ],
    )?;
    if added == 1 {
        // An older update is superseded by this one.
        tx.execute(
            "UPDATE system_notices SET resolved_ms=?2, resolved_by='system:newer' WHERE kind='cli_update' AND key<>?1 AND resolved_ms IS NULL",
            params![format!("cli_update:{latest}"), now_ms()],
        )?;
    }
    tx.commit()?;
    Ok((added == 1).then_some(title))
}

async fn tell_admins(st: &FrontState, text: &str) -> anyhow::Result<()> {
    let admins: Vec<String> = st
        .db
        .call(|c| {
            let mut q =
                c.prepare("SELECT id FROM users WHERE instance_admin=1 AND disabled=0 AND directory_missing=0")?;
            Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
        .await?;
    let m = Message {
        company: "system".into(),
        kind: "cli_update".into(),
        text: text.to_owned(),
        task_id: None,
        link: st.notifier.system_link(),
        ref_id: None,
        choices: None,
    };
    for id in admins {
        deliver(st, &id, &m).await;
    }
    Ok(())
}

type S = State<Arc<FrontState>>;

pub fn routes() -> Router<Arc<FrontState>> {
    Router::new()
        .route("/api/system", get(overview))
        .route("/api/system/cli/check", post(check_now))
        .route("/api/system/cli/install", post(install))
        .route("/api/system/cli/rollback", post(rollback))
        .route("/api/system/cli/token", put(set_token))
        .route("/api/system/notices/{id}/dismiss", post(dismiss))
        .merge(crate::notify_settings::routes())
}

/// The instance admin behind a request, as an audit actor; writes also need a same-origin JSON call.
pub(crate) async fn admin(st: &FrontState, method: &Method, headers: &HeaderMap) -> Result<String, Box<Response>> {
    if !csrf_ok(method, headers) {
        return Err(Box::new(error(
            StatusCode::FORBIDDEN,
            "cross-site or non-JSON write refused",
        )));
    }
    match current_user(st, headers).await {
        Some(u) if u.instance_admin => Ok(format!("human:{}", u.id)),
        Some(_) => Err(Box::new(error(StatusCode::FORBIDDEN, "instance admins only"))),
        None => Err(Box::new(error(StatusCode::UNAUTHORIZED, "log in first"))),
    }
}

fn internal(e: anyhow::Error) -> Response {
    tracing::error!("system: {e:#}");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

async fn overview(State(st): S, headers: HeaderMap) -> Response {
    if let Err(r) = admin(&st, &Method::GET, &headers).await {
        return *r;
    }
    let rows = st
        .db
        .call(|c| {
            let mut q = c.prepare(
                "SELECT id, kind, title, body, created_ms, resolved_ms, resolved_by, key FROM system_notices
                 ORDER BY resolved_ms IS NOT NULL, created_ms DESC LIMIT 50",
            )?;
            let notices: Vec<serde_json::Value> = q
                .query_map([], |r| {
                    Ok(json!({"id": r.get::<_, i64>(0)?, "kind": r.get::<_, String>(1)?, "title": r.get::<_, String>(2)?,
                              "body": r.get::<_, String>(3)?, "created_ms": r.get::<_, i64>(4)?,
                              "resolved_ms": r.get::<_, Option<i64>>(5)?, "resolved_by": r.get::<_, Option<String>>(6)?,
                              "key": r.get::<_, String>(7)?}))
                })?
                .collect::<Result<_, _>>()?;
            let mut q = c.prepare(
                "SELECT version, status, installed_ms, checked_ms, detail FROM cli_versions
                 WHERE status<>'candidate' ORDER BY installed_ms DESC LIMIT 20",
            )?;
            let versions: Vec<serde_json::Value> = q
                .query_map([], |r| {
                    Ok(json!({"version": r.get::<_, String>(0)?, "status": r.get::<_, String>(1)?,
                              "installed_ms": r.get::<_, i64>(2)?, "checked_ms": r.get::<_, Option<i64>>(3)?,
                              "detail": r.get::<_, Option<String>>(4)?}))
                })?
                .collect::<Result<_, _>>()?;
            Ok((notices, versions))
        })
        .await;
    let (notices, versions) = match rows {
        Ok(v) => v,
        Err(e) => return internal(e),
    };
    let token_set_ms = std::fs::metadata(cli::probe_token_file(&st.cfg))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64);
    let check = st.system.check.lock().unwrap().clone();
    let job = st.system.job.lock().unwrap().clone();
    Json(json!({
        "notices": notices,
        "cli": {
            "versions": versions,
            "latest": check.latest,
            "checked_ms": check.checked_ms,
            "check_error": check.error,
            "checks": !st.cfg.cli_latest.trim().is_empty(),
            "token_set_ms": token_set_ms,
            "job": job,
        },
    }))
    .into_response()
}

async fn check_now(State(st): S, headers: HeaderMap) -> Response {
    if let Err(r) = admin(&st, &Method::POST, &headers).await {
        return *r;
    }
    // The outcome, error included, is in the overview.
    let _ = check(&st).await;
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallBody {
    version: String,
}

async fn install(State(st): S, headers: HeaderMap, Json(b): Json<InstallBody>) -> Response {
    let actor = match admin(&st, &Method::POST, &headers).await {
        Ok(a) => a,
        Err(r) => return *r,
    };
    if !cli::valid_version(&b.version) {
        return error(StatusCode::BAD_REQUEST, "invalid version");
    }
    if !cli::probe_token_file(&st.cfg).exists() {
        return error(StatusCode::BAD_REQUEST, "set a probe token first");
    }
    {
        let mut job = st.system.job.lock().unwrap();
        if job.as_ref().is_some_and(|j| j.state == "running") {
            return error(StatusCode::CONFLICT, "an install is already running");
        }
        *job = Some(Job {
            version: b.version.clone(),
            state: "running",
            error: None,
            started_ms: now_ms(),
        });
    }
    let st2 = st.clone();
    tokio::spawn(async move {
        let v = b.version;
        let res = cli::install(&st2.cfg, &v, &actor).await;
        if res.is_ok() {
            let (key, actor) = (format!("cli_update:{v}"), actor.clone());
            let _ = st2
                .db
                .call(move |c| {
                    c.execute(
                        "UPDATE system_notices SET resolved_ms=?2, resolved_by=?3 WHERE key=?1 AND resolved_ms IS NULL",
                        params![key, now_ms(), actor],
                    )?;
                    Ok(())
                })
                .await;
        }
        let mut job = st2.system.job.lock().unwrap();
        if let Some(j) = job.as_mut() {
            match res {
                Ok(_) => j.state = "ok",
                Err(e) => (j.state, j.error) = ("failed", Some(format!("{e:#}"))),
            }
        }
    });
    StatusCode::ACCEPTED.into_response()
}

async fn rollback(State(st): S, headers: HeaderMap) -> Response {
    let actor = match admin(&st, &Method::POST, &headers).await {
        Ok(a) => a,
        Err(r) => return *r,
    };
    if st
        .system
        .job
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|j| j.state == "running")
    {
        return error(StatusCode::CONFLICT, "an install is running");
    }
    match cli::rollback(&st.cfg, &actor) {
        Ok(v) => Json(json!({ "active": v })).into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, &format!("{e:#}")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenBody {
    token: String,
}

async fn set_token(State(st): S, headers: HeaderMap, Json(b): Json<TokenBody>) -> Response {
    let actor = match admin(&st, &Method::PUT, &headers).await {
        Ok(a) => a,
        Err(r) => return *r,
    };
    match cli::set_probe_token(&st.cfg, &b.token, &actor) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, &format!("{e:#}")),
    }
}

async fn dismiss(State(st): S, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    let actor = match admin(&st, &Method::POST, &headers).await {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let res = st
        .db
        .call(move |c| {
            Ok(c.execute(
                "UPDATE system_notices SET resolved_ms=?2, resolved_by=?3 WHERE id=?1 AND resolved_ms IS NULL",
                params![id, now_ms(), actor],
            )?)
        })
        .await;
    match res {
        Ok(1) => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => error(StatusCode::NOT_FOUND, "no open notice with this id"),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::Config;
    use crate::db::{INSTANCE_MIGRATIONS, open};
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    pub(crate) const PW: &str = "correct horse battery";

    pub(crate) fn cfg(dir: &std::path::Path, latest: &str) -> Config {
        let fake = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fake-claude");
        toml::from_str(&format!(
            "data_dir = {:?}\nrun_dir = {:?}\ncli_installer = \"mkdir -p {{dir}}/bin && cp {} {{dir}}/bin/claude\"\ncli_probe_model = \"fake:success\"\ncli_latest = {:?}",
            dir.join("data"),
            dir.join("run"),
            fake.display(),
            latest
        ))
        .unwrap()
    }

    pub(crate) async fn front(c: Config) -> Arc<FrontState> {
        crate::front::add_user(&c, "ada", "ada@example.org", "Ada", PW, true).unwrap();
        crate::front::add_user(&c, "bob", "bob@example.org", "Bob", PW, false).unwrap();
        let db = crate::front::open_instance(&c).unwrap();
        Arc::new(FrontState::new(c, db).unwrap())
    }

    pub(crate) async fn call(
        st: &Arc<FrontState>,
        cookie: &str,
        method: &str,
        uri: &str,
        body: &str,
    ) -> (StatusCode, serde_json::Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("cookie", cookie)
            .body(Body::from(body.to_owned()))
            .unwrap();
        let resp = crate::front::public_router(st.clone()).oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    pub(crate) async fn login(st: &Arc<FrontState>, username: &str) -> String {
        let req = Request::builder()
            .method("POST")
            .uri("/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(json!({"username": username, "password": PW}).to_string()))
            .unwrap();
        let resp = crate::front::public_router(st.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let set = resp.headers().get("set-cookie").unwrap().to_str().unwrap();
        set.split(';').next().unwrap().to_owned()
    }

    fn open_notices(st: &FrontState) -> Vec<String> {
        let c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        let mut q = c
            .prepare("SELECT key FROM system_notices WHERE resolved_ms IS NULL")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[tokio::test]
    async fn no_notice_without_a_managed_version() {
        let dir = tempfile::tempdir().unwrap();
        let st = front(cfg(dir.path(), "echo 2.0.0")).await;
        check(&st).await.unwrap();
        assert!(open_notices(&st).is_empty());
        assert_eq!(
            st.system.check.lock().unwrap().latest.as_deref(),
            Some("2.0.0"),
            "still shown"
        );
    }

    #[tokio::test]
    async fn a_new_version_is_noticed_once_installed_by_click_and_rolled_back() {
        let dir = tempfile::tempdir().unwrap();
        let st = front(cfg(dir.path(), "echo 2.0.0")).await;
        cli::install(&st.cfg, "1.0.0", "test").await.unwrap();
        check(&st).await.unwrap();
        check(&st).await.unwrap();
        assert_eq!(open_notices(&st), ["cli_update:2.0.0"], "one notice per version");

        let bob = login(&st, "bob").await;
        assert_eq!(call(&st, &bob, "GET", "/api/system", "").await.0, StatusCode::FORBIDDEN);
        let ada = login(&st, "ada").await;
        let (s, v) = call(&st, &ada, "GET", "/api/system", "").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["cli"]["latest"], "2.0.0");
        assert_eq!(v["cli"]["token_set_ms"], serde_json::Value::Null);

        let install_body = r#"{"version":"2.0.0"}"#;
        let (s, v) = call(&st, &ada, "POST", "/api/system/cli/install", install_body).await;
        assert_eq!(
            (s, v["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some("set a probe token first"))
        );
        let (s, _) = call(
            &st,
            &ada,
            "PUT",
            "/api/system/cli/token",
            r#"{"token":"sk-ant-oat01-x"}"#,
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _) = call(&st, &ada, "POST", "/api/system/cli/install", install_body).await;
        assert_eq!(s, StatusCode::ACCEPTED);
        let job = loop {
            let (_, v) = call(&st, &ada, "GET", "/api/system", "").await;
            if v["cli"]["job"]["state"] != "running" {
                break v["cli"]["job"].clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(job["state"], "ok", "{job}");
        let c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        assert_eq!(cli::active_version(&c).unwrap().as_deref(), Some("2.0.0"));
        assert!(open_notices(&st).is_empty(), "the install resolves its notice");
        check(&st).await.unwrap();
        assert!(open_notices(&st).is_empty(), "an installed version is no news");

        let (s, v) = call(&st, &ada, "POST", "/api/system/cli/rollback", "").await;
        assert_eq!((s, v["active"].as_str()), (StatusCode::OK, Some("1.0.0")));
        check(&st).await.unwrap();
        assert!(
            open_notices(&st).is_empty(),
            "a rolled-back version is not offered again"
        );
    }

    #[tokio::test]
    async fn a_newer_version_supersedes_and_dismiss_resolves() {
        let dir = tempfile::tempdir().unwrap();
        let st = front(cfg(dir.path(), "echo 2.0.0")).await;
        cli::install(&st.cfg, "1.0.0", "test").await.unwrap();
        check(&st).await.unwrap();
        let mut c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        assert_eq!(
            update_notice(&mut c, "2.1.0").unwrap().as_deref(),
            Some("Claude CLI 2.1.0 is available")
        );
        assert_eq!(open_notices(&st), ["cli_update:2.1.0"]);
        let id: i64 = c
            .query_row("SELECT id FROM system_notices WHERE resolved_ms IS NULL", [], |r| {
                r.get(0)
            })
            .unwrap();
        let ada = login(&st, "ada").await;
        let uri = format!("/api/system/notices/{id}/dismiss");
        assert_eq!(call(&st, &ada, "POST", &uri, "").await.0, StatusCode::NO_CONTENT);
        assert!(open_notices(&st).is_empty());
        assert_eq!(call(&st, &ada, "POST", &uri, "").await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn admins_missing_from_the_directory_are_not_told() {
        let dir = tempfile::tempdir().unwrap();
        let st = front(cfg(dir.path(), "echo 2.0.0")).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let hook = Router::new().fallback(move |body: String| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(body);
                StatusCode::OK
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, hook).await });
        let ch = json!({"kind": "webhook", "url": format!("http://{addr}/h"), "secret": "0123456789abcdef"});
        let c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        c.execute(
            "INSERT INTO user_channels(user_id, kind, config) SELECT id, 'webhook', ?1 FROM users WHERE username='ada'",
            [ch.to_string()],
        )
        .unwrap();
        c.execute(
            "UPDATE users SET directory=1, directory_missing=1 WHERE username='ada'",
            [],
        )
        .unwrap();
        tell_admins(&st, "news").await.unwrap();
        assert!(rx.try_recv().is_err(), "Ada cannot sign in, so she is not told");
        c.execute("UPDATE users SET directory_missing=0", []).unwrap();
        tell_admins(&st, "news").await.unwrap();
        assert!(rx.try_recv().unwrap().contains("news"));
    }
}
