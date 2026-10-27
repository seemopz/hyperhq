//! The front server: public API and `/health` on TCP, account coordination for workers on a Unix
//! socket. It owns the instance database; company data stays with the workers.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;

use crate::config::{Config, validate_slug};
use crate::db::{Db, INSTANCE_MIGRATIONS, now_ms, open};
use crate::uds::{self, Client};

pub struct FrontState {
    pub cfg: Config,
    pub db: Db,
}

type S = State<Arc<FrontState>>;

pub fn open_instance(cfg: &Config) -> anyhow::Result<Db> {
    Ok(Db::new(open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?))
}

pub fn public_router(st: Arc<FrontState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/companies/{slug}/{*rest}", any(proxy))
        .with_state(st)
}

pub fn internal_router(st: Arc<FrontState>) -> Router {
    Router::new()
        .route("/internal/companies/{slug}/account", get(company_account))
        .route("/internal/accounts/{id}/pause", post(pause_account))
        .with_state(st)
}

/// Binds both listeners. A busy port is an error; another port is never chosen (spec §18).
pub async fn serve(st: Arc<FrontState>, shutdown: impl Future<Output = ()> + Send + 'static) -> anyhow::Result<()> {
    let addr = st.cfg.front.listen;
    let tcp = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("port {} busy or not bindable", addr))?;
    let internal = uds::bind_exclusive(&st.cfg.front_socket())?;
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        shutdown.await;
        let _ = tx.send(true);
    });
    let wait = |mut rx: tokio::sync::watch::Receiver<bool>| async move {
        let _ = rx.wait_for(|v| *v).await;
    };
    let internal_srv = axum::serve(internal, internal_router(st.clone())).with_graceful_shutdown(wait(rx.clone()));
    let public_srv = axum::serve(tcp, public_router(st.clone())).with_graceful_shutdown(wait(rx));
    tracing::info!(%addr, "front listening");
    let (a, b) = tokio::join!(public_srv, internal_srv);
    let _ = std::fs::remove_file(st.cfg.front_socket());
    a?;
    b?;
    Ok(())
}

fn worker(st: &FrontState, slug: &str) -> Client {
    Client::new(st.cfg.worker_socket(slug))
}

async fn companies(db: &Db) -> anyhow::Result<Vec<(String, String)>> {
    db.call(|c| {
        let mut s = c.prepare("SELECT slug, account_id FROM companies ORDER BY slug")?;
        Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?)
    })
    .await
}

async fn health(State(st): S) -> Response {
    let list = match companies(&st.db).await {
        Ok(l) => l,
        Err(e) => {
            tracing::error!("health: {e:#}");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"status": "degraded", "error": "instance db"})),
            )
                .into_response();
        }
    };
    let stale_after = 3 * st.cfg.tick_ms as i64 + 5_000;
    let mut workers = Vec::new();
    let mut ok = true;
    for (slug, _) in list {
        let h = tokio::time::timeout(Duration::from_secs(2), worker(&st, &slug).get("/health")).await;
        let entry = match h {
            Ok(Ok(r)) if r.status.is_success() => {
                let v: serde_json::Value = r.json().unwrap_or_default();
                let tick_age = now_ms() - v["last_tick_ms"].as_i64().unwrap_or(0);
                if tick_age > stale_after {
                    ok = false;
                }
                json!({
                    "company": slug, "reachable": true, "tick_age_ms": tick_age,
                    "queued": v["queued"], "running": v["running"], "paused_until_ms": v["paused_until_ms"],
                })
            }
            _ => {
                ok = false;
                json!({"company": slug, "reachable": false})
            }
        };
        workers.push(entry);
    }
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({"status": if ok { "ok" } else { "degraded" }, "workers": workers})),
    )
        .into_response()
}

async fn proxy(State(st): S, Path((slug, rest)): Path<(String, String)>, req: Request) -> Response {
    if validate_slug(&slug).is_err() {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "unknown company"}))).into_response();
    }
    let s = slug.clone();
    let known = st
        .db
        .call(move |c| {
            Ok(c.query_row("SELECT 1 FROM companies WHERE slug=?1", [s], |_| Ok(()))
                .optional()?
                .is_some())
        })
        .await;
    if !matches!(known, Ok(true)) {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "unknown company"}))).into_response();
    }
    let query = req.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
    let uri = format!("/{rest}{query}");
    if uri.starts_with("/internal") {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response();
    }
    let method: Method = req.method().clone();
    let ct = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body: Bytes = match axum::body::to_bytes(req.into_body(), 16 << 20).await {
        Ok(b) => b,
        Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
    };
    let headers: Vec<(&str, &str)> = ct.as_deref().map(|c| vec![("content-type", c)]).unwrap_or_default();
    match worker(&st, &slug).request(method, &uri, &headers, body).await {
        Ok(r) => {
            let mut resp = Response::new(Body::from(r.body));
            *resp.status_mut() = r.status;
            if let Some(ct) = r.content_type.and_then(|c| HeaderValue::from_str(&c).ok()) {
                resp.headers_mut().insert("content-type", ct);
            }
            resp
        }
        Err(e) => {
            tracing::warn!(company = %slug, "worker unreachable: {e:#}");
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": "company worker unreachable"})),
            )
                .into_response()
        }
    }
}

async fn company_account(State(st): S, Path(slug): Path<String>) -> Response {
    let res = st
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT a.id, COALESCE(a.paused_until_ms, 0) FROM companies c JOIN accounts a ON a.id=c.account_id
                 WHERE c.slug=?1",
                [slug],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?)
        })
        .await;
    match res {
        Ok(Some((id, until))) => Json(json!({"account_id": id, "paused_until_ms": until})).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::error!("account lookup: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pause {
    until_ms: i64,
}

/// Persists the pause (extend-only) and tells every worker of a company on that account.
async fn pause_account(State(st): S, Path(id): Path<String>, Json(p): Json<Pause>) -> StatusCode {
    let i = id.clone();
    let res = st
        .db
        .call(move |c| {
            c.execute(
                "UPDATE accounts SET paused_until_ms = MAX(COALESCE(paused_until_ms, 0), ?2) WHERE id=?1",
                params![i, p.until_ms],
            )?;
            let mut s = c.prepare("SELECT slug FROM companies WHERE account_id=?1")?;
            Ok(s.query_map([&i], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await;
    let slugs = match res {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("pause: {e:#}");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
    };
    tracing::warn!(account = %id, until_ms = p.until_ms, "billing account paused by rate limit");
    for slug in slugs {
        let c = worker(&st, &slug);
        let body = json!({"until_ms": p.until_ms});
        tokio::spawn(async move {
            if let Err(e) = c.post_json("/internal/account-pause", &body).await {
                tracing::warn!(company = %slug, "could not forward pause: {e:#}");
            }
        });
    }
    StatusCode::NO_CONTENT
}

/// `guildhq admin` commands write the instance database directly.
pub fn add_account(cfg: &Config, id: &str, kind: &str) -> anyhow::Result<()> {
    let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    c.execute("INSERT INTO accounts(id, kind) VALUES(?1, ?2)", params![id, kind])
        .context("adding account")?;
    Ok(())
}

pub fn add_company(cfg: &Config, slug: &str, account: &str) -> anyhow::Result<()> {
    validate_slug(slug)?;
    let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    c.execute(
        "INSERT INTO companies(slug, account_id, created_ms) VALUES(?1, ?2, ?3)",
        params![slug, account, now_ms()],
    )
    .context("adding company (does the account exist?)")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn cfg(dir: &std::path::Path) -> Config {
        toml::from_str(&format!(
            "data_dir = {:?}\nrun_dir = {:?}\n[front]\nlisten = \"127.0.0.1:0\"",
            dir.join("data"),
            dir.join("run")
        ))
        .unwrap()
    }

    #[tokio::test]
    async fn busy_port_fails_fast() {
        let dir = tempfile::tempdir().unwrap();
        let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut c = cfg(dir.path());
        c.front.listen = taken.local_addr().unwrap();
        let db = open_instance(&c).unwrap();
        let err = serve(Arc::new(FrontState { cfg: c, db }), std::future::pending())
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("busy"), "{err:#}");
    }

    /// A stand-in worker that records what it receives.
    fn fake_worker(path: std::path::PathBuf, healthy: bool) -> Arc<Mutex<Vec<String>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        let listener = uds::bind_exclusive(&path).unwrap();
        let app = Router::new()
            .route(
                "/health",
                get(move || async move {
                    Json(json!({"company":"x","last_tick_ms": if healthy { now_ms() } else { 1 },"queued":0,"running":0,"paused_until_ms":0}))
                }),
            )
            .route(
                "/internal/account-pause",
                post(move |body: String| {
                    let s = s.clone();
                    async move {
                        s.lock().unwrap().push(body);
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route("/tasks/{id}", get(|Path(id): Path<String>| async move { Json(json!({"id": id})) }));
        tokio::spawn(async move { axum::serve(listener, app).await });
        seen
    }

    async fn state(dir: &std::path::Path) -> Arc<FrontState> {
        let c = cfg(dir);
        add_account(&c, "a", "subscription").unwrap();
        add_account(&c, "b", "subscription").unwrap();
        for (slug, acc) in [("one", "a"), ("two", "a"), ("three", "b")] {
            add_company(&c, slug, acc).unwrap();
        }
        let db = open_instance(&c).unwrap();
        Arc::new(FrontState { cfg: c, db })
    }

    async fn send(router: Router, method: &str, uri: &str, body: &str) -> (StatusCode, serde_json::Value) {
        use tower::ServiceExt;
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    #[tokio::test]
    async fn pause_fans_out_to_companies_on_same_account() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let one = fake_worker(st.cfg.worker_socket("one"), true);
        let two = fake_worker(st.cfg.worker_socket("two"), true);
        let three = fake_worker(st.cfg.worker_socket("three"), true);
        let (s, _) = send(
            internal_router(st.clone()),
            "POST",
            "/internal/accounts/a/pause",
            r#"{"until_ms":123}"#,
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(one.lock().unwrap().len(), 1);
        assert_eq!(two.lock().unwrap().len(), 1);
        assert!(three.lock().unwrap().is_empty());
        let (_, acc) = send(
            internal_router(st.clone()),
            "GET",
            "/internal/companies/two/account",
            "",
        )
        .await;
        assert_eq!(acc, json!({"account_id": "a", "paused_until_ms": 123}));
        // Extend-only.
        send(
            internal_router(st.clone()),
            "POST",
            "/internal/accounts/a/pause",
            r#"{"until_ms":5}"#,
        )
        .await;
        let (_, acc) = send(internal_router(st), "GET", "/internal/companies/one/account", "").await;
        assert_eq!(acc["paused_until_ms"], 123);
    }

    #[tokio::test]
    async fn health_degraded_when_worker_down() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), true);
        fake_worker(st.cfg.worker_socket("two"), true);
        let (s, h) = send(public_router(st.clone()), "GET", "/health", "").await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{h}");
        assert_eq!(
            h["workers"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|w| w["reachable"] == false)
                .count(),
            1
        );
        fake_worker(st.cfg.worker_socket("three"), true);
        let (s, h) = send(public_router(st), "GET", "/health", "").await;
        assert_eq!(s, StatusCode::OK, "{h}");
    }

    #[tokio::test]
    async fn health_degraded_when_scheduler_stalls() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), true);
        fake_worker(st.cfg.worker_socket("two"), false);
        fake_worker(st.cfg.worker_socket("three"), true);
        let (s, _) = send(public_router(st), "GET", "/health", "").await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn proxy_forwards_to_worker_socket() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), true);
        let (s, v) = send(public_router(st.clone()), "GET", "/api/companies/one/tasks/t1", "").await;
        assert_eq!((s, v), (StatusCode::OK, json!({"id": "t1"})));
        assert_eq!(
            send(public_router(st.clone()), "GET", "/api/companies/nope/tasks/t1", "")
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send(public_router(st.clone()), "GET", "/api/companies/two/tasks/t1", "")
                .await
                .0,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            send(
                public_router(st),
                "POST",
                "/api/companies/one/internal/account-pause",
                "{}"
            )
            .await
            .0,
            StatusCode::NOT_FOUND,
            "internal routes are not reachable from outside"
        );
    }
}
