//! The front server: public API and `/health` on TCP, the link for workers on a Unix
//! socket. It owns the instance database; company data stays with the workers.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;

use crate::auth::{self, User};
use crate::config::{Config, validate_slug};
use crate::db::{Db, INSTANCE_MIGRATIONS, now_ms, open};
use crate::ldap::Who;
use crate::uds::{self, Client};

pub struct FrontState {
    pub cfg: Config,
    pub db: Db,
    /// Proves to workers that identity headers come from the front (spec §7: agent runs share the
    /// worker's OS user and could otherwise reach its socket and claim to be anyone).
    pub secret: String,
    pub notifier: crate::notify::Notifier,
    pub system: crate::system::SystemState,
    pub telegram: crate::telegram::Links,
}

impl FrontState {
    pub fn new(cfg: Config, db: Db) -> anyhow::Result<Self> {
        let secret = load_or_create_secret(&cfg.data_dir.join("front.secret"))?;
        let stored = crate::notify_settings::load_at_start(&cfg);
        let notifier = crate::notify::Notifier::new(&cfg.notify, &cfg.data_dir, &stored)?;
        Ok(FrontState {
            cfg,
            db,
            secret,
            notifier,
            system: Default::default(),
            telegram: Default::default(),
        })
    }
}

/// The front's secret lives in a file only the front's OS user can read; workers only learn its hash.
fn load_or_create_secret(path: &std::path::Path) -> anyhow::Result<String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(s) = std::fs::read_to_string(path) {
        let s = s.trim().to_owned();
        if s.len() >= 32 {
            return Ok(s);
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let (secret, _) = auth::new_token();
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(secret.as_bytes())?;
    Ok(secret)
}

type S = State<Arc<FrontState>>;

pub fn open_instance(cfg: &Config) -> anyhow::Result<Db> {
    Ok(Db::new(open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?))
}

pub fn public_router(st: Arc<FrontState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/auth/login", post(login))
        .route("/auth/logout", post(logout))
        .route("/auth/me", get(me))
        .route("/auth/password", post(change_password))
        .route("/api/users", get(list_users).post(create_user))
        .route("/api/users/{id}", axum::routing::patch(update_user))
        .route("/api/company/{*rest}", any(proxy))
        .route("/hooks/{routine}", post(routine_hook))
        .merge(crate::notify::routes())
        .merge(crate::system::routes())
        .merge(crate::telegram::routes())
        .route(
            "/api/{*rest}",
            any(|| async { error(StatusCode::NOT_FOUND, "not found") }),
        )
        .fallback_service(web_app(&st.cfg.web_dir))
        .with_state(st)
}

/// A routine's webhook (spec §6.6, off unless enabled). No session: the routine's token, checked by
/// the worker, is the credential.
async fn routine_hook(State(st): S, Path(routine): Path<String>, headers: HeaderMap, body: Body) -> Response {
    let token = headers
        .get("x-hyperhq-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if token.is_empty() || routine.contains('/') {
        return error(StatusCode::UNAUTHORIZED, "token required");
    }
    let Ok(Some(slug)) = the_company(&st.db).await else {
        return error(StatusCode::UNAUTHORIZED, "token required");
    };
    // The worker decides whether an oversized body matters: only a routine that takes it refuses.
    let mut hdrs = vec![("x-hyperhq-token", token.as_str())];
    let body = match axum::body::to_bytes(body, crate::worker::routines::WEBHOOK_BODY_MAX).await {
        Ok(b) => b,
        Err(_) => {
            hdrs.push(("x-hyperhq-body-too-large", "1"));
            Bytes::new()
        }
    };
    match worker(&st, &slug)
        .request(
            Method::POST,
            &format!("/internal/routines/{routine}/webhook"),
            &hdrs,
            body,
        )
        .await
    {
        Ok(r) => {
            let mut resp = Response::new(Body::from(r.body));
            *resp.status_mut() = r.status;
            // Only `Retry-After` (on a 429): nothing else of the worker's reaches an anonymous caller.
            if let Some((_, v)) = r.passed.iter().find(|(k, _)| k == "retry-after")
                && let Ok(v) = HeaderValue::from_str(v)
            {
                resp.headers_mut().insert(axum::http::header::RETRY_AFTER, v);
            }
            resp
        }
        // The same answer as a wrong token: callers learn nothing about the instance.
        Err(_) => error(StatusCode::UNAUTHORIZED, "token required"),
    }
}

/// The single-page app: real files from `web_dir`, `index.html` for every other path (client-side
/// routes). `index.html` is never cached, so a new version is picked up on reload.
fn web_app(dir: &std::path::Path) -> axum::routing::MethodRouter {
    use tower_http::services::{ServeDir, ServeFile};
    use tower_http::set_header::SetResponseHeaderLayer;
    let index = tower::ServiceBuilder::new()
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        .service(ServeFile::new(dir.join("index.html")));
    axum::routing::get_service(ServeDir::new(dir).fallback(index))
}

pub(crate) fn error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn session_token(headers: &HeaderMap) -> Option<String> {
    let header = headers.get("cookie")?.to_str().ok()?;
    auth::cookie(header, auth::SESSION_COOKIE).map(str::to_owned)
}

pub(crate) async fn current_user(st: &FrontState, headers: &HeaderMap) -> Option<User> {
    let token = session_token(headers)?;
    st.db.call(move |c| auth::session_user(c, &token)).await.ok().flatten()
}

/// Who is calling: a logged-in person, a company-scoped service key passed through to the worker,
/// a run's own token (a run on a remote runner reaching HyperHQ's MCP tools), or a remote runner
/// with its token or pairing code.
pub(crate) enum Caller {
    User(User),
    ServiceKey(String),
    Run(String),
    Runner(String),
}

const MUTATING: &[Method] = &[Method::POST, Method::PUT, Method::PATCH, Method::DELETE];

/// Cookie-authenticated writes must be JSON (or an upload's raw bytes) and, when the browser says where they come from,
/// come from this host. Together with `SameSite=Lax` this stops cross-site request forgery.
pub(crate) fn csrf_ok(method: &Method, headers: &HeaderMap) -> bool {
    if !MUTATING.contains(method) {
        return true;
    }
    // JSON, or the raw bytes of a file upload: neither crosses sites without a CORS preflight, which
    // is never granted. Raw bytes only for `PUT`, which is preflighted whatever its type.
    let typed = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.starts_with("application/json") || (*method == Method::PUT && v == "application/octet-stream")
        });
    let origin_ok = match (headers.get("origin"), headers.get("host")) {
        (None, _) => true,
        (Some(o), Some(h)) => {
            let (o, h) = (o.to_str().unwrap_or(""), h.to_str().unwrap_or("-"));
            o.split_once("://").is_some_and(|(_, rest)| rest == h)
        }
        (Some(_), None) => false,
    };
    typed && origin_ok
}

async fn authenticate(
    st: &FrontState,
    method: &Method,
    headers: &HeaderMap,
    slug: &str,
) -> Result<Caller, Box<Response>> {
    if let Some(bearer) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        let prefix = format!("ghq_sk_{slug}_");
        return if bearer.starts_with(&prefix) {
            Ok(Caller::ServiceKey(bearer.to_owned()))
        } else if ["rk", "rr", "rp"]
            .iter()
            .any(|kind| bearer.starts_with(&format!("ghq_{kind}_{slug}_")))
        {
            Ok(Caller::Runner(bearer.to_owned()))
        } else {
            Err(Box::new(error(
                StatusCode::UNAUTHORIZED,
                "unknown service key, or a key of another company",
            )))
        };
    }
    if let Some(token) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Run "))
    {
        // Run tokens are 64 hex digits (`auth::new_token`); the worker checks whether the run is live.
        return if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(Caller::Run(token.to_owned()))
        } else {
            Err(Box::new(error(StatusCode::UNAUTHORIZED, "malformed run token")))
        };
    }
    let Some(user) = current_user(st, headers).await else {
        return Err(Box::new(error(StatusCode::UNAUTHORIZED, "log in first")));
    };
    if !csrf_ok(method, headers) {
        return Err(Box::new(error(
            StatusCode::FORBIDDEN,
            "cross-site or non-JSON write refused",
        )));
    }
    Ok(Caller::User(user))
}

/// Headers the worker trusts. Built from scratch, so nothing a client sends under these names
/// reaches the worker.
pub(crate) fn identity_headers(st: &FrontState, caller: &Caller) -> Vec<(&'static str, String)> {
    match caller {
        Caller::User(u) => vec![
            ("x-hyperhq-front", st.secret.clone()),
            ("x-hyperhq-user-id", u.id.clone()),
            ("x-hyperhq-user-name", u.name.clone()),
            (
                "x-hyperhq-instance-admin",
                if u.instance_admin { "1" } else { "0" }.to_owned(),
            ),
        ],
        Caller::ServiceKey(k) => vec![("authorization", format!("Bearer {k}"))],
        // The front's secret marks the call as coming from outside: only runner runs may.
        Caller::Run(t) => vec![
            ("authorization", format!("Run {t}")),
            ("x-hyperhq-front", st.secret.clone()),
        ],
        Caller::Runner(t) => vec![("authorization", format!("Runner {t}"))],
    }
}

// Failed logins answer no sooner than this, so timing cannot tell local accounts from LDAP ones.
#[cfg(not(test))]
const FAILED_LOGIN_FLOOR: Duration = Duration::from_millis(1000);
#[cfg(test)]
const FAILED_LOGIN_FLOOR: Duration = Duration::from_millis(300);

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

async fn login(State(st): S, headers: HeaderMap, Json(b): Json<LoginBody>) -> Response {
    let started = tokio::time::Instant::now();
    if !csrf_ok(&Method::POST, &headers) {
        return error(StatusCode::FORBIDDEN, "cross-site or non-JSON write refused");
    }
    // One throttle per person, however the login is spelled (LDAP matches uid without regard to
    // case, and usernames are lowercase).
    let login = b.username.trim().to_lowercase();
    let l1 = login.clone();
    let res = async {
        match st.db.call(move |c| auth::login_lookup(c, &l1)).await? {
            auth::Lookup::Throttled => Ok(auth::Login::Throttled),
            auth::Lookup::Found(account) => {
                let (pw, check) = (b.password.clone(), account.clone());
                let mut user = tokio::task::spawn_blocking(move || auth::login_check(check, &pw)).await?;
                // Not a local account: the directory may know the person (spec §14). A linked
                // account is looked up by its stable id, so a fallback username still signs in.
                let who = match &account {
                    auth::Account::Directory {
                        directory_id: Some(id),
                        disabled: false,
                        ..
                    } => Some(Who::Id(id)),
                    auth::Account::Directory {
                        user, disabled: false, ..
                    } => Some(Who::Uid(&user.username)),
                    auth::Account::Unknown => Some(Who::Uid(&login)),
                    _ => None,
                };
                if let (Some(who), Some(cfg)) = (who, st.cfg.ldap.clone()) {
                    match crate::ldap::authenticate(&cfg, who, &b.password).await {
                        Ok(Some(du)) => {
                            user = directory_login(&st, &cfg, du).await?;
                            if user.is_none() {
                                tracing::warn!(
                                    "LDAP vouched for {login}, but that account is disabled or not linked to the directory"
                                );
                            }
                        }
                        Ok(None) => {}
                        Err(e) => tracing::warn!("LDAP sign-in failed: {e:#}"),
                    }
                }
                st.db.call(move |c| auth::login_record(c, &login, user)).await
            }
        }
    }
    .await;
    match res {
        Ok(auth::Login::Ok { user, token }) => {
            let secure = if st.cfg.front.secure_cookies { "; Secure" } else { "" };
            let cookie = format!(
                "{}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}{secure}",
                auth::SESSION_COOKIE,
                auth::SESSION_TTL_MS / 1000
            );
            let mut resp = Json(json!({ "user": user })).into_response();
            if let Ok(v) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert("set-cookie", v);
            }
            resp
        }
        Ok(auth::Login::Invalid) => {
            tokio::time::sleep_until(started + FAILED_LOGIN_FLOOR).await;
            error(StatusCode::UNAUTHORIZED, "invalid username or password")
        }
        Ok(auth::Login::Throttled) => error(StatusCode::TOO_MANY_REQUESTS, "too many failed logins; try again later"),
        Err(e) => {
            tracing::error!("login: {e:#}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PasswordChange {
    current: String,
    new: String,
}

/// A person changes their own local password. The current one is checked like a login (same
/// throttle); every other session of theirs ends.
async fn change_password(State(st): S, headers: HeaderMap, Json(b): Json<PasswordChange>) -> Response {
    if !csrf_ok(&Method::POST, &headers) {
        return error(StatusCode::FORBIDDEN, "cross-site or non-JSON write refused");
    }
    let (Some(user), Some(token)) = (current_user(&st, &headers).await, session_token(&headers)) else {
        return error(StatusCode::UNAUTHORIZED, "log in first");
    };
    if let Err(e) = auth::check_new_password(&b.new) {
        return error(StatusCode::BAD_REQUEST, &format!("{e:#}"));
    }
    let login = user.username.clone();
    let res: anyhow::Result<Response> = async {
        let l1 = login.clone();
        let account = match st.db.call(move |c| auth::login_lookup(c, &l1)).await? {
            auth::Lookup::Throttled => {
                return Ok(error(StatusCode::TOO_MANY_REQUESTS, "too many failed attempts; try again later"));
            }
            auth::Lookup::Found(account) => account,
        };
        let hash = tokio::task::spawn_blocking(move || {
            auth::login_check(account, &b.current).map(|_| auth::hash_password(&b.new)).transpose()
        })
        .await??;
        let Some(hash) = hash else {
            st.db.call(move |c| auth::login_record(c, &login, None)).await?;
            return Ok(error(StatusCode::FORBIDDEN, "the current password is wrong"));
        };
        let uid = user.id.clone();
        let res = st
            .db
            .call(move |c| {
                let c = c.transaction()?;
                auth::set_password_hash(&c, &user.id, &hash, Some(&token))?;
                // Like the other sessions, a Telegram chat linked from one of them goes.
                crate::telegram::unlink(&c, &user.id, &format!("human:{}", user.id))?;
                c.execute("DELETE FROM login_failures WHERE email=?1", [auth::throttle_key(&user.username)])?;
                c.execute(
                    "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'user.password', ?3, '{}')",
                    params![now_ms(), format!("human:{}", user.id), user.id],
                )?;
                c.commit()?;
                Ok(())
            })
            .await;
        if res.is_ok() {
            crate::telegram::forget_codes(&st, &uid);
        }
        res.map(|()| StatusCode::NO_CONTENT.into_response())
            .or_else(|e| Ok(error(StatusCode::BAD_REQUEST, &format!("{e:#}"))))
    }
    .await;
    res.unwrap_or_else(|e| {
        tracing::error!("password change: {e:#}");
        error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    })
}

/// The local user for a person LDAP vouched for, with company roles from their groups. Roles are
/// pushed to the workers in the background; a worker that is down catches up at the next login.
async fn directory_login(
    st: &Arc<FrontState>,
    cfg: &crate::ldap::LdapConfig,
    du: crate::ldap::DirUser,
) -> anyhow::Result<Option<User>> {
    let (admin, role) = crate::ldap::roles(cfg, &du.groups);
    let Some(user) = st.db.call(move |c| auth::directory_user(c, &du, admin)).await? else {
        return Ok(None);
    };
    // Without group mappings LDAP decides only the login and instance admin, never membership.
    if cfg.groups.is_empty() {
        return Ok(Some(user));
    }
    let (st, u) = (st.clone(), user.clone());
    let turn = role_sync_turn(&u.id);
    tokio::spawn(async move {
        let company = match the_company(&st.db).await {
            Ok(Some(c)) => c,
            // No company yet: nothing to sync; the login itself works.
            Ok(None) => return,
            Err(e) => return tracing::warn!("LDAP role sync skipped: {e:#}"),
        };
        push_role(&st, &company, &u, role, turn).await;
    });
    Ok(Some(user))
}

/// Pushes a directory person's company role (`None`: not a member) to the company's worker;
/// false when the worker did not take it. Pushes for one person go out one after another, newest
/// last; an older one that has not started yet is dropped (the newer one carries fresher roles),
/// so roles from a stale sign-in never overwrite fresher ones.
pub(crate) async fn push_role(
    st: &FrontState,
    company: &str,
    u: &User,
    role: Option<String>,
    (seq, turn): (u64, Arc<tokio::sync::Mutex<()>>),
) -> bool {
    let _turn = turn.lock().await;
    if !role_sync_is_latest(&u.id, seq) {
        return true;
    }
    let body = serde_json::to_vec(&json!({"name": u.name, "role": role})).unwrap_or_default();
    let uri = format!("/members/{}/sync", u.id);
    match system_request(st, company, "ldap", Method::PUT, &uri, body.into()).await {
        Ok(r) if r.status.is_success() => return true,
        Ok(r) => tracing::warn!(%company, "LDAP role sync refused: {}", r.status),
        Err(e) => tracing::warn!(%company, "LDAP role sync failed: {e:#}"),
    }
    false
}

type RoleSyncs = std::collections::HashMap<String, (u64, Arc<tokio::sync::Mutex<()>>)>;
static ROLE_SYNCS: std::sync::LazyLock<std::sync::Mutex<RoleSyncs>> = std::sync::LazyLock::new(Default::default);

/// A number for this sign-in's role push (higher is newer) and the person's push lock.
pub(crate) fn role_sync_turn(user: &str) -> (u64, Arc<tokio::sync::Mutex<()>>) {
    let mut all = ROLE_SYNCS.lock().unwrap_or_else(|p| p.into_inner());
    let entry = all.entry(user.to_owned()).or_default();
    entry.0 += 1;
    (entry.0, entry.1.clone())
}

fn role_sync_is_latest(user: &str, seq: u64) -> bool {
    let all = ROLE_SYNCS.lock().unwrap_or_else(|p| p.into_inner());
    all.get(user).is_some_and(|e| e.0 == seq)
}

async fn logout(State(st): S, headers: HeaderMap) -> Response {
    // A cross-site form must not log people out.
    if !csrf_ok(&Method::POST, &headers) {
        return error(StatusCode::FORBIDDEN, "cross-site or non-JSON write refused");
    }
    if let Some(token) = session_token(&headers) {
        let _ = st.db.call(move |c| auth::logout(c, &token)).await;
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    let clear = format!("{}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0", auth::SESSION_COOKIE);
    if let Ok(v) = HeaderValue::from_str(&clear) {
        resp.headers_mut().insert("set-cookie", v);
    }
    resp
}

async fn me(State(st): S, headers: HeaderMap) -> Response {
    match current_user(&st, &headers).await {
        Some(u) => Json(json!({ "user": u })).into_response(),
        None => error(StatusCode::UNAUTHORIZED, "log in first"),
    }
}

async fn require_instance_admin(st: &FrontState, headers: &HeaderMap) -> Result<User, Box<Response>> {
    match current_user(st, headers).await {
        Some(u) if u.instance_admin => Ok(u),
        Some(_) => Err(Box::new(error(StatusCode::FORBIDDEN, "instance admins only"))),
        None => Err(Box::new(error(StatusCode::UNAUTHORIZED, "log in first"))),
    }
}

/// People of the instance, for adding them to companies (instance admins only).
async fn list_users(State(st): S, headers: HeaderMap) -> Response {
    if let Err(r) = require_instance_admin(&st, &headers).await {
        return *r;
    }
    let res = st
        .db
        .call(|c| {
            let mut q = c.prepare(
                "SELECT id, username, email, name, instance_admin, disabled, directory, directory_missing
                 FROM users ORDER BY name",
            )?;
            Ok(q.query_map([], |r| {
                Ok(json!({"id": r.get::<_, String>(0)?, "username": r.get::<_, String>(1)?,
                          "email": r.get::<_, String>(2)?, "name": r.get::<_, String>(3)?,
                          "instance_admin": r.get::<_, bool>(4)?, "disabled": r.get::<_, bool>(5)?,
                          "directory": r.get::<_, bool>(6)?, "directory_missing": r.get::<_, bool>(7)?}))
            })?
            .collect::<Result<Vec<_>, _>>()?)
        })
        .await;
    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => {
            tracing::error!("users: {e:#}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewUser {
    username: String,
    email: String,
    name: String,
    /// A first password the person changes later (at least 12 characters).
    password: String,
}

async fn create_user(State(st): S, headers: HeaderMap, Json(b): Json<NewUser>) -> Response {
    if !csrf_ok(&Method::POST, &headers) {
        return error(StatusCode::FORBIDDEN, "cross-site or non-JSON write refused");
    }
    let admin = match require_instance_admin(&st, &headers).await {
        Ok(u) => u,
        Err(r) => return *r,
    };
    let res = st
        .db
        .call(move |c| {
            let u = auth::add_user(c, &b.username, &b.email, &b.name, &b.password, false)?;
            c.execute(
                "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'user.add', ?3, ?4)",
                params![
                    now_ms(),
                    format!("human:{}", admin.id),
                    u.id,
                    json!({"username": u.username, "email": u.email}).to_string()
                ],
            )?;
            Ok(u)
        })
        .await;
    match res {
        Ok(u) => (StatusCode::CREATED, Json(json!({ "user": u }))).into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, &format!("{e:#}")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UserPatch {
    disabled: Option<bool>,
    /// A new local password set by an instance admin; the person's sessions end.
    password: Option<String>,
    /// Lets LDAP vouch for this (local) user from now on, keeping its id (spec §14).
    directory: Option<bool>,
    /// A new username; the person's sessions stay.
    username: Option<String>,
}

async fn update_user(State(st): S, headers: HeaderMap, Path(id): Path<String>, Json(p): Json<UserPatch>) -> Response {
    if !csrf_ok(&Method::PATCH, &headers) {
        return error(StatusCode::FORBIDDEN, "cross-site or non-JSON write refused");
    }
    let admin = match require_instance_admin(&st, &headers).await {
        Ok(u) => u,
        Err(r) => return *r,
    };
    if admin.id == id && p.disabled == Some(true) {
        return error(StatusCode::BAD_REQUEST, "you cannot disable yourself");
    }
    // A stolen session must not be enough to take over the account.
    if admin.id == id && p.password.is_some() {
        return error(
            StatusCode::BAD_REQUEST,
            "change your own password on your profile page; it needs the current one",
        );
    }
    let hash = match p.password.clone() {
        None => None,
        Some(pw) => {
            if let Err(e) = auth::check_new_password(&pw) {
                return error(StatusCode::BAD_REQUEST, &format!("{e:#}"));
            }
            match tokio::task::spawn_blocking(move || auth::hash_password(&pw)).await {
                Ok(Ok(h)) => Some(h),
                _ => return error(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
            }
        }
    };
    let (reset, target) = (hash.is_some(), id.clone());
    let res = st
        .db
        .call(move |c| {
            let c = c.transaction()?;
            // First, so a PATCH that turns an account local can also set its password or username.
            if let Some(d) = p.directory {
                if d {
                    // A fresh mark drops an old link (an entry recreated under a new id): the next
                    // sign-in whose uid is the username links the account again, keeping its id.
                    c.execute(
                        "UPDATE users SET directory_id=NULL, directory_missing=0 WHERE id=?1 AND directory=0",
                        [&id],
                    )?;
                    c.execute("UPDATE users SET directory=1 WHERE id=?1", [&id])?;
                } else {
                    // The presence job skips local accounts, so its flag would never clear.
                    c.execute("UPDATE users SET directory=0, directory_missing=0 WHERE id=?1", [&id])?;
                }
                c.execute(
                    "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'user.update', ?3, ?4)",
                    params![now_ms(), format!("human:{}", admin.id), id, json!({"directory": d}).to_string()],
                )?;
            }
            if let Some(h) = &hash {
                auth::set_password_hash(&c, &id, h, None)?;
                crate::telegram::unlink(&c, &id, &format!("human:{}", admin.id))?;
                c.execute(
                    "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'user.password', ?3, '{}')",
                    params![now_ms(), format!("human:{}", admin.id), id],
                )?;
            }
            if let Some(raw) = &p.username {
                let new = auth::rename_user(&c, &id, raw)?;
                c.execute(
                    "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'user.update', ?3, ?4)",
                    params![now_ms(), format!("human:{}", admin.id), id, json!({"username": new}).to_string()],
                )?;
            }
            if let Some(d) = p.disabled {
                c.execute("UPDATE users SET disabled=?2 WHERE id=?1", params![id, d])?;
                if d {
                    // Disabling logs the person out everywhere.
                    c.execute("DELETE FROM sessions WHERE user_id=?1", [&id])?;
                }
                c.execute(
                    "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'user.update', ?3, ?4)",
                    params![now_ms(), format!("human:{}", admin.id), id, json!({"disabled": d}).to_string()],
                )?;
            }
            c.commit()?;
            Ok(())
        })
        .await;
    match res {
        Ok(()) => {
            if reset {
                crate::telegram::forget_codes(&st, &target);
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => error(StatusCode::BAD_REQUEST, &format!("{e:#}")),
    }
}

pub fn internal_router(st: Arc<FrontState>) -> Router {
    Router::new()
        .route("/internal/companies/{slug}/link", get(company_link))
        .merge(crate::notify::internal_routes())
        .with_state(st)
}

/// Binds both listeners. A busy port is an error; another port is never chosen (spec §18).
pub async fn serve(st: Arc<FrontState>, shutdown: impl Future<Output = ()> + Send + 'static) -> anyhow::Result<()> {
    let addr = st.cfg.front.listen;
    let tcp = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("port {} busy or not bindable", addr))?;
    let internal = uds::bind_exclusive(&st.cfg.front_socket())?;
    if let Some(name) = &st.cfg.front_socket_group {
        let group = nix::unistd::Group::from_name(name)?
            .with_context(|| format!("front_socket_group {name:?} does not exist"))?;
        std::os::unix::fs::chown(st.cfg.front_socket(), None, Some(group.gid.as_raw()))
            .with_context(|| format!("giving the front socket to group {name}"))?;
    }
    tokio::spawn(crate::db::snapshot_loop(
        st.cfg.instance_db(),
        st.cfg.data_dir.join("snapshots"),
        "instance",
    ));
    tokio::spawn(crate::system::check_loop(st.clone()));
    tokio::spawn(crate::telegram::poll_loop(st.clone()));
    tokio::spawn(crate::telegram::agent_chat::relay_loop(st.clone()));
    if st.cfg.ldap.is_some() {
        tokio::spawn(crate::directory::sync_loop(st.clone()));
    }
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        shutdown.await;
        let _ = tx.send(true);
    });
    let wait = |mut rx: tokio::sync::watch::Receiver<bool>| async move {
        let _ = rx.wait_for(|v| *v).await;
    };
    let internal_srv = axum::serve(
        internal,
        internal_router(st.clone()).into_make_service_with_connect_info::<Peer>(),
    )
    .with_graceful_shutdown(wait(rx.clone()));
    let public_srv = axum::serve(tcp, public_router(st.clone())).with_graceful_shutdown(wait(rx));
    tracing::info!(%addr, "front listening");
    let (a, b) = tokio::join!(public_srv, internal_srv);
    let _ = std::fs::remove_file(st.cfg.front_socket());
    a?;
    b?;
    Ok(())
}

/// A request to a worker as the front itself (`system:<who>`, instance admin).
pub(crate) async fn system_request(
    st: &FrontState,
    slug: &str,
    who: &str,
    method: Method,
    uri: &str,
    body: Bytes,
) -> anyhow::Result<crate::uds::Response> {
    let ident = identity_headers(
        st,
        &Caller::User(User {
            id: format!("system:{who}"),
            username: String::new(),
            email: String::new(),
            name: who.to_owned(),
            instance_admin: true,
        }),
    );
    let mut headers: Vec<(&str, &str)> = ident.iter().map(|(k, v)| (*k, v.as_str())).collect();
    headers.push(("content-type", "application/json"));
    worker(st, slug).request(method, uri, &headers, body).await
}

pub(crate) fn worker(st: &FrontState, slug: &str) -> Client {
    Client::new(st.cfg.worker_socket(slug))
}

/// The slug of the instance's one company, once `company-add` has run.
pub async fn the_company(db: &Db) -> anyhow::Result<Option<String>> {
    db.call(|c| {
        Ok(c.query_row("SELECT slug FROM companies LIMIT 1", [], |r| r.get(0))
            .optional()?)
    })
    .await
}

/// For an external monitor: overall status and the worker's state. The company name is not shown.
async fn health(State(st): S) -> Response {
    let slug = match the_company(&st.db).await {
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
    // Why the instance is degraded, so a monitor (and a dev setup) can tell the causes apart.
    let mut problems: Vec<&'static str> = Vec::new();
    let mut entry = serde_json::Value::Null;
    if slug.is_none() {
        problems.push("no_company");
    }
    if let Some(slug) = slug {
        let h = tokio::time::timeout(Duration::from_secs(2), worker(&st, &slug).get("/health")).await;
        entry = match h {
            Ok(Ok(r)) if r.status.is_success() => {
                let v: serde_json::Value = r.json().unwrap_or_default();
                let tick_age = now_ms() - v["last_tick_ms"].as_i64().unwrap_or(0);
                // A worker that has not learned the front's key refuses every person's request.
                let linked = v["front_linked"].as_bool().unwrap_or(false);
                if tick_age > stale_after {
                    problems.push("scheduler_stale");
                }
                if !linked {
                    problems.push("worker_unlinked");
                }
                // Fail closed: only a worker that says it runs agents in bubblewrap is healthy.
                if v["sandbox"] != "bwrap" {
                    problems.push("sandbox_off");
                }
                json!({
                    "reachable": true, "tick_age_ms": tick_age,
                    "queued": v["queued"], "running": v["running"],
                    "sandbox": v["sandbox"],
                    // Informational: a monitor may alert when it exceeds ~13 h (two missed copies).
                    "snapshot_age_ms": v["last_snapshot_ms"].as_i64().map(|t| now_ms() - t),
                })
            }
            _ => {
                problems.push("worker_unreachable");
                json!({"reachable": false})
            }
        };
    }
    let ok = problems.is_empty();
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({
            "status": if ok { "ok" } else { "degraded" },
            "worker": entry,
            "problems": problems,
            "instance_snapshot_age_ms": crate::db::newest_snapshot_ms(&st.cfg.data_dir.join("snapshots"), "instance")
                .map(|t| now_ms() - t),
        })),
    )
        .into_response()
}

async fn proxy(State(st): S, Path(rest): Path<String>, req: Request) -> Response {
    let slug = match the_company(&st.db).await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("proxy: {e:#}");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    };
    // Authenticate first, so the state of the instance cannot be probed without logging in.
    let caller = match authenticate(&st, req.method(), req.headers(), slug.as_deref().unwrap_or("")).await {
        Ok(c) => c,
        Err(resp) => return *resp,
    };
    let Some(slug) = slug else {
        // Without a company no token can be valid: `authenticate("")` has nothing to check it against.
        if matches!(caller, Caller::ServiceKey(_) | Caller::Run(_) | Caller::Runner(_)) {
            return error(StatusCode::UNAUTHORIZED, "unauthorized");
        }
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "no company yet: run hyperhq admin company-add",
        );
    };
    let rest = rest.trim_start_matches('/');
    let first = rest.split('/').next().unwrap_or("");
    // A run token reaches the three MCP routes and nothing else; they live on the worker's agent socket.
    let mcp = matches!(
        (req.method(), rest),
        (&Method::GET, "mcp/tools") | (&Method::POST, "mcp/call" | "mcp/ack")
    );
    if matches!(caller, Caller::Run(_)) != mcp {
        return error(StatusCode::NOT_FOUND, "not found");
    }
    // A runner's credential reaches the runner routes and nothing else, and only it does.
    if matches!(caller, Caller::Runner(_)) != (first == "runner") {
        return error(StatusCode::NOT_FOUND, "not found");
    }
    // Worker-internal routes, its unauthenticated health and (for everyone else) agents' MCP
    // endpoint stay off the API.
    if (!mcp && matches!(first, "internal" | "health" | "mcp")) || rest.split('/').any(|seg| seg == ".." || seg == ".")
    {
        return error(StatusCode::NOT_FOUND, "not found");
    }
    let query = req.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
    // Forward the path as the browser encoded it: `rest` is decoded, and a space, a non-ASCII
    // letter or `%3F` in a file name would otherwise break the request or turn into a query.
    let raw = req.uri().path().strip_prefix("/api/company").unwrap_or("/");
    let uri = format!("/{}{query}", raw.trim_start_matches('/'));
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
    let ident = identity_headers(&st, &caller);
    let mut headers: Vec<(&str, &str)> = ident.iter().map(|(k, v)| (*k, v.as_str())).collect();
    if let Some(c) = ct.as_deref() {
        headers.push(("content-type", c));
    }
    let target = if mcp {
        Client::new(st.cfg.worker_mcp_socket(&slug))
    } else {
        worker(&st, &slug)
    };
    match target.request(method, &uri, &headers, body).await {
        Ok(r) => {
            let mut resp = Response::new(Body::from(r.body));
            *resp.status_mut() = r.status;
            if let Some(ct) = r.content_type.and_then(|c| HeaderValue::from_str(&c).ok()) {
                resp.headers_mut().insert("content-type", ct);
            }
            for (k, v) in r.passed {
                if let (Ok(k), Ok(v)) = (axum::http::HeaderName::try_from(k), HeaderValue::from_str(&v)) {
                    resp.headers_mut().insert(k, v);
                }
            }
            // Agent-made files come through here: the browser must never guess a scriptable type.
            resp.headers_mut()
                .insert("x-content-type-options", HeaderValue::from_static("nosniff"));
            // An open tab compares it with the first one it saw and offers a reload after an update.
            // Only here, behind the login: /health and the login page name no version.
            resp.headers_mut()
                .insert("x-hyperhq-version", HeaderValue::from_static(env!("CARGO_PKG_VERSION")));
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

/// The OS user on the other end of the internal socket.
#[derive(Clone, Copy, Debug)]
pub struct Peer {
    pub uid: u32,
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, tokio::net::UnixListener>> for Peer {
    fn connect_info(stream: axum::serve::IncomingStream<'_, tokio::net::UnixListener>) -> Self {
        Peer {
            uid: stream.io().peer_cred().map(|c| c.uid()).unwrap_or(u32::MAX),
        }
    }
}

/// Companies a caller may speak for: all of them for root or the front's own user (single-user
/// setups, admin tools), else only the one whose worker user it is (`hq-<slug>`).
pub(crate) fn speaks_for(peer: Peer, slug: &str) -> bool {
    let me = nix::unistd::getuid().as_raw();
    if peer.uid == 0 || peer.uid == me {
        return true;
    }
    nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(peer.uid))
        .ok()
        .flatten()
        .is_some_and(|u| u.name == format!("hq-{slug}"))
}

/// What a worker learns from the front: the front's key hash and the CLI its company uses.
async fn company_link(
    State(st): S,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<Peer>,
    Path(slug): Path<String>,
) -> Response {
    if !speaks_for(peer, &slug) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let res = st
        .db
        .call(move |c| {
            let known = c
                .query_row("SELECT 1 FROM companies WHERE slug=?1", [&slug], |_| Ok(()))
                .optional()?
                .is_some();
            if known {
                Ok(Some(crate::cli::for_company(c, &slug)?))
            } else {
                Ok(None)
            }
        })
        .await;
    match res {
        Ok(Some(cli)) => Json(json!({
            "front_auth_hash": auth::sha256_hex(&st.secret),
            "cli_path": cli,
        }))
        .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::error!("company lookup: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Returns the new user's id.
pub fn add_user(
    cfg: &Config,
    username: &str,
    email: &str,
    name: &str,
    password: &str,
    instance_admin: bool,
) -> anyhow::Result<String> {
    let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    let u = auth::add_user(&c, username, email, name, password, instance_admin).context("adding user")?;
    c.execute(
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, 'system:admin-cli', 'user.add', ?2, ?3)",
        params![now_ms(), u.id, json!({"username": u.username, "email": u.email, "instance_admin": instance_admin}).to_string()],
    )?;
    Ok(u.id)
}

pub fn rename_user(cfg: &Config, old: &str, new: &str) -> anyhow::Result<()> {
    let mut c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    let tx = c.transaction()?;
    let id: String = tx
        .query_row(
            "SELECT id FROM users WHERE username=?1",
            [old.trim().to_lowercase()],
            |r| r.get(0),
        )
        .optional()?
        .with_context(|| format!("no user {old:?}"))?;
    let new = auth::rename_user(&tx, &id, new)?;
    tx.execute(
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, 'system:admin-cli', 'user.update', ?2, ?3)",
        params![now_ms(), id, json!({"username": new}).to_string()],
    )?;
    tx.commit()?;
    Ok(())
}

/// The way back in for someone locked out: a sole Owner has nobody to reset them in the UI.
// shortcut: Telegram link codes live in the running front's memory, so one requested before the
// reset stays usable until it expires (10 min); restart the front if that matters.
pub fn reset_password(cfg: &Config, username: &str, password: &str) -> anyhow::Result<()> {
    auth::check_new_password(password)?;
    // Hashing is slow on purpose: done before the transaction, next to a running front.
    let hash = auth::hash_password(password)?;
    let mut c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    let tx = c.transaction()?;
    let (id, name): (String, String) = tx
        .query_row(
            "SELECT id,username FROM users WHERE username=?1",
            [username.trim().to_lowercase()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .with_context(|| format!("no user {username:?}"))?;
    auth::set_password_hash(&tx, &id, &hash, None)?;
    crate::telegram::unlink(&tx, &id, "system:admin-cli")?;
    tx.execute("DELETE FROM login_failures WHERE email=?1", [auth::throttle_key(&name)])?;
    tx.execute(
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, 'system:admin-cli', 'user.password', ?2, '{}')",
        params![now_ms(), id],
    )?;
    tx.commit()?;
    Ok(())
}

/// `hyperhq admin` commands write the instance database directly.
pub fn add_company(cfg: &Config, slug: &str) -> anyhow::Result<()> {
    validate_slug(slug)?;
    let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    if let Some(existing) = c
        .query_row("SELECT slug FROM companies LIMIT 1", [], |r| r.get::<_, String>(0))
        .optional()?
    {
        anyhow::bail!("this instance already runs company {existing}; run another company as its own instance");
    }
    c.execute(
        "INSERT INTO companies(slug, created_ms) VALUES(?1, ?2)",
        params![slug, now_ms()],
    )
    .context("adding company")?;
    c.execute(
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, 'system:admin-cli', 'company.add', ?2, '{}')",
        params![now_ms(), slug],
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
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
    async fn serves_index_for_unknown_paths_but_not_api() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path());
        let web = dir.path().join("web");
        std::fs::create_dir_all(web.join("assets")).unwrap();
        std::fs::write(web.join("index.html"), "<!doctype html><title>HyperHQ</title>").unwrap();
        std::fs::write(web.join("assets/app.js"), "console.log(1)").unwrap();
        c.web_dir = web;
        let db = open_instance(&c).unwrap();
        let st = Arc::new(FrontState::new(c, db).unwrap());
        let ((s, _), h) = send_with(public_router(st.clone()), "GET", "/c/home/board", "", &[]).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h.get("cache-control").unwrap(), "no-cache");
        let ((s, _), _) = send_with(public_router(st.clone()), "GET", "/assets/app.js", "", &[]).await;
        assert_eq!(s, StatusCode::OK);
        let ((s, _), _) = send_with(public_router(st.clone()), "GET", "/api/nope", "", &[]).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "unknown API paths are not the app");
        let ((_, v), _) = send_with(public_router(st), "GET", "/health", "", &[]).await;
        assert_eq!(
            v["status"], "degraded",
            "health is still the JSON health check (no company yet)"
        );
    }

    #[tokio::test]
    async fn busy_port_fails_fast() {
        let dir = tempfile::tempdir().unwrap();
        let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut c = cfg(dir.path());
        c.front.listen = taken.local_addr().unwrap();
        let db = open_instance(&c).unwrap();
        let err = serve(Arc::new(FrontState::new(c, db).unwrap()), std::future::pending())
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("busy"), "{err:#}");
    }

    /// A stand-in worker; healthy ones run sandboxed, like a server.
    fn fake_worker(path: std::path::PathBuf, healthy: bool) {
        fake_worker_health(
            path,
            json!({"company":"x","last_tick_ms": if healthy { now_ms() } else { 1 },"queued":0,"running":0,"front_linked":true,"sandbox":"bwrap"}),
        )
    }

    /// A stand-in worker whose `/health` answers `health`.
    fn fake_worker_health(path: std::path::PathBuf, health: serde_json::Value) {
        let listener = uds::bind_exclusive(&path).unwrap();
        let app = Router::new()
            .route("/health", get(move || async move { Json(health) }))
            // Must never be reached through the proxy.
            .route(
                "/internal/routines/{id}/webhook",
                post(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/tasks/{id}",
                get(|Path(id): Path<String>| async move { Json(json!({"id": id})) }),
            )
            .route("/me", get(|| async { Json(json!({"role": "member"})) }))
            .route(
                "/echo",
                any(|headers: HeaderMap| async move {
                    let pick = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_owned);
                    Json(json!({
                        "user": pick("x-hyperhq-user-id"),
                        "admin": pick("x-hyperhq-instance-admin"),
                        "auth": pick("authorization"),
                    }))
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await });
    }

    pub(crate) const PW: &str = "correct horse battery";

    pub(crate) async fn state(dir: &std::path::Path) -> Arc<FrontState> {
        let c = cfg(dir);
        add_user(&c, "ada", "ada@example.org", "Ada", PW, false).unwrap();
        add_company(&c, "one").unwrap();
        let db = open_instance(&c).unwrap();
        Arc::new(FrontState::new(c, db).unwrap())
    }

    /// Like [`state`], with a Telegram bot (id 123) whose API is the mock at `api`.
    pub(crate) async fn state_with_telegram(dir: &std::path::Path, api: String) -> Arc<FrontState> {
        let c = cfg(dir);
        add_user(&c, "ada", "ada@example.org", "Ada", PW, false).unwrap();
        add_company(&c, "one").unwrap();
        let db = open_instance(&c).unwrap();
        let mut st = FrontState::new(c, db).unwrap();
        st.notifier.telegram_api = api;
        st.notifier.reload(&crate::notify_settings::Stored {
            telegram_token: Some("123:TOKEN".into()),
            ..Default::default()
        });
        Arc::new(st)
    }

    /// An instance before `company-add`.
    async fn state_without_company(dir: &std::path::Path) -> Arc<FrontState> {
        let c = cfg(dir);
        add_user(&c, "ada", "ada@example.org", "Ada", PW, false).unwrap();
        let db = open_instance(&c).unwrap();
        Arc::new(FrontState::new(c, db).unwrap())
    }

    #[test]
    fn password_set_lets_a_locked_out_user_back_in() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(dir.path());
        add_user(&cfg, "ada", "ada@example.org", "Ada", PW, true).unwrap();
        let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        let auth::Login::Ok { token, .. } = auth::login(&c, "ada", PW).unwrap() else {
            panic!("login");
        };
        for _ in 0..5 {
            auth::login_lookup(&c, "ada").unwrap();
        }
        assert!(matches!(auth::login(&c, "ada", PW).unwrap(), auth::Login::Throttled));

        let new = "a brand new password";
        reset_password(&cfg, " Ada ", new).unwrap();
        assert!(auth::session_user(&c, &token).unwrap().is_none());
        assert!(matches!(auth::login(&c, "ada", new).unwrap(), auth::Login::Ok { .. }));
        assert!(matches!(auth::login(&c, "ada", PW).unwrap(), auth::Login::Invalid));

        let e = reset_password(&cfg, "bob", new).unwrap_err().to_string();
        assert!(e.contains("no user"), "{e}");
        let e = reset_password(&cfg, "ada", "short").unwrap_err().to_string();
        assert!(e.contains("at least 12"), "{e}");
        assert!(matches!(auth::login(&c, "ada", new).unwrap(), auth::Login::Ok { .. }));
    }

    #[tokio::test]
    async fn a_second_company_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let err = add_company(&st.cfg, "two").unwrap_err();
        assert!(format!("{err:#}").contains("already runs company one"), "{err:#}");
        let n: i64 = st
            .db
            .call(|c| Ok(c.query_row("SELECT count(*) FROM companies", [], |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn company_api_reaches_the_one_worker() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), true);
        assert_eq!(authed(&st, "GET", "/api/company/me", "").await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn company_api_before_setup() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_without_company(dir.path()).await;
        let (s, v) = authed(&st, "GET", "/api/company/tasks", "").await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert!(v["error"].as_str().unwrap().contains("no company yet"), "{v}");
        let (s, _) = send(public_router(st.clone()), "GET", "/api/company/tasks", "").await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "login comes first");
        let (s, _) = send_with(
            public_router(st),
            "GET",
            "/api/company/tasks",
            "",
            &[("authorization", "Bearer ghq_sk__x")],
        )
        .await
        .0;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "a forged token learns nothing");
    }

    #[tokio::test]
    async fn old_company_paths_are_gone() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), true);
        for path in ["/api/companies", "/api/companies/one/tasks"] {
            assert_eq!(authed(&st, "GET", path, "").await.0, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn routine_hooks_need_a_token_and_reach_the_worker() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let (s, _) = send(public_router(st.clone()), "POST", "/hooks/r1", "").await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "no token");
        // No worker answers: the same 401 as a wrong token.
        let h = [("x-hyperhq-token", "t")];
        let ((s, _), _) = send_with(public_router(st.clone()), "POST", "/hooks/r1", "", &h).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let sock = st.cfg.worker_socket("one");
        let listener = uds::bind_exclusive(&sock).unwrap();
        let app = Router::new().route(
            "/internal/routines/{id}/webhook",
            post(|Path(id): Path<String>, headers: HeaderMap, body: String| async move {
                let too_large = headers.contains_key("x-hyperhq-body-too-large");
                Json(json!({"fired": id, "len": body.len(), "too_large": too_large}))
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });
        for (sent, len, too_large) in [(0, 0, false), (16 * 1024, 16 * 1024, false), (16 * 1024 + 1, 0, true)] {
            let ((s, v), _) = send_with(public_router(st.clone()), "POST", "/hooks/r1", &"a".repeat(sent), &h).await;
            assert_eq!(
                (s, v),
                (
                    StatusCode::OK,
                    json!({"fired": "r1", "len": len, "too_large": too_large})
                ),
                "{sent} bytes"
            );
        }
    }

    #[tokio::test]
    async fn admin_commands_leave_an_audit_trail() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let actions: Vec<String> = st
            .db
            .call(|c| {
                let mut q = c.prepare("SELECT action || ':' || target FROM instance_audit ORDER BY seq")?;
                Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        for want in ["user.add:", "company.add:one"] {
            assert!(
                actions.iter().any(|a| a.starts_with(want)),
                "{want} missing in {actions:?}"
            );
        }
    }

    /// The internal router as the front's own OS user would reach it.
    fn internal(st: Arc<FrontState>) -> Router {
        internal_router(st).layer(axum::extract::connect_info::MockConnectInfo(Peer {
            uid: nix::unistd::getuid().as_raw(),
        }))
    }

    #[tokio::test]
    async fn other_os_users_cannot_speak_for_other_companies() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        // uid 1 is `daemon` on macOS and Debian: neither root, nor us, nor an hq-* user.
        let stranger = internal_router(st).layer(axum::extract::connect_info::MockConnectInfo(Peer { uid: 1 }));
        let (s, _) = send(stranger, "GET", "/internal/companies/one/link", "").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn worker_notifications_reach_a_persons_webhook() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let app = Router::new().fallback(move |body: String| {
            let tx = tx.clone();
            async move {
                let _ = tx.send(body);
                StatusCode::OK
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let cfg =
            json!({"kind": "webhook", "url": format!("http://{addr}/h"), "secret": "0123456789abcdef"}).to_string();
        let uid = st
            .db
            .call(move |c| {
                let uid: String = c.query_row("SELECT id FROM users WHERE username='ada'", [], |r| r.get(0))?;
                c.execute(
                    "INSERT INTO user_channels(user_id, kind, config) VALUES(?1, 'webhook', ?2)",
                    rusqlite::params![uid, cfg],
                )?;
                Ok(uid)
            })
            .await
            .unwrap();
        // The company's worker knows who its members are; "mallory" is not one of them.
        let members = json!([{"user_id": uid}]);
        let wapp = Router::new().route("/members", get(move || async move { Json(members) }));
        std::fs::create_dir_all(&st.cfg.run_dir).unwrap();
        let sock = tokio::net::UnixListener::bind(st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(sock, wapp).await });
        let body = json!({"items": [
            {"id": "n0", "user_id": "mallory", "kind": "question", "task_id": "t1", "message": "Phish"},
            {"id": "n1", "user_id": uid, "kind": "question", "task_id": "t1", "message": "Which disk?"}]})
        .to_string();
        let stranger = internal_router(st.clone()).layer(axum::extract::connect_info::MockConnectInfo(Peer { uid: 1 }));
        assert_eq!(
            send(stranger, "POST", "/internal/companies/one/notify", &body).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(internal(st.clone()), "POST", "/internal/companies/one/notify", &body).await,
            (StatusCode::OK, json!({"retry": []}))
        );
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&got).unwrap();
        assert_eq!(
            (v["company"].as_str(), v["text"].as_str()),
            (Some("one"), Some("Which disk?"))
        );
        assert!(rx.try_recv().is_err(), "nothing went to a non-member");
        // A channel that fails: only that person's item comes back for a retry.
        let dead = json!({"kind": "webhook", "url": "http://127.0.0.1:1/h", "secret": "0123456789abcdef"}).to_string();
        let u2 = uid.clone();
        st.db
            .call(move |c| {
                Ok(c.execute(
                    "UPDATE user_channels SET config=?2 WHERE user_id=?1",
                    rusqlite::params![u2, dead],
                )?)
            })
            .await
            .unwrap();
        assert_eq!(
            send(internal(st), "POST", "/internal/companies/one/notify", &body).await,
            (StatusCode::OK, json!({"retry": ["n1"]}))
        );
    }

    #[tokio::test]
    async fn telegram_sends_are_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new().fallback(move |Json(b): Json<serde_json::Value>| async move {
            tx.send(b).unwrap();
            Json(json!({"ok": true, "result": {"message_id": 7}}))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        let uid = st
            .db
            .call(|c| {
                let uid: String = c.query_row("SELECT id FROM users WHERE username='ada'", [], |r| r.get(0))?;
                c.execute(
                    "INSERT INTO user_channels(user_id, kind, config) VALUES(?1, 'telegram', ?2)",
                    rusqlite::params![uid, r#"{"kind":"telegram","chat_id":"42","verified":true}"#],
                )?;
                // Older than 30 days: pruned with the next insert.
                c.execute(
                    "INSERT INTO telegram_sent VALUES('123', '42', 1, 'one', NULL, 'question', ?1, 1, NULL)",
                    [&uid],
                )?;
                Ok(uid)
            })
            .await
            .unwrap();
        let members = json!([{"user_id": uid}]);
        let wapp = Router::new().route("/members", get(move || async move { Json(members) }));
        std::fs::create_dir_all(&st.cfg.run_dir).unwrap();
        let sock = tokio::net::UnixListener::bind(st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(sock, wapp).await });
        let body = json!({"items": [
            {"id": "n1", "user_id": uid, "kind": "question", "task_id": "t1", "message": "Which disk?",
             "ref_id": "q1:100", "choices": {"recommended": 0, "options": [
                {"label": "sdb", "consequence": null}, {"label": "sdc", "consequence": null}]}}]})
        .to_string();
        assert_eq!(
            send(internal(st.clone()), "POST", "/internal/companies/one/notify", &body).await,
            (StatusCode::OK, json!({"retry": []}))
        );
        let rows: Vec<String> = st
            .db
            .call(|c| {
                let mut q = c.prepare(
                    "SELECT bot_id||'/'||chat_id||'/'||message_id||'/'||company||'/'||task_id||'/'||kind||'/'||user_id||'/'||ref_id
                     FROM telegram_sent",
                )?;
                Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(
            rows,
            [format!("123/42/7/one/t1/question/{uid}/q1:100")],
            "the old row is pruned"
        );
        // The worker's options are the buttons.
        assert_eq!(
            rx.try_recv().unwrap()["reply_markup"]["inline_keyboard"],
            json!([[{"text": "★ sdb", "callback_data": "o:0"}], [{"text": "sdc", "callback_data": "o:1"}]])
        );
    }

    #[tokio::test]
    async fn telegram_channel_cannot_be_set_by_hand() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), "http://127.0.0.1:1".into()).await;
        let by_hand =
            json!({"channel": {"kind": "telegram", "chat_id": "999", "verified": true}, "enabled": false}).to_string();
        let rows = |st: &Arc<FrontState>| {
            let st = st.clone();
            async move {
                st.db
                    .call(|c| {
                        Ok(c.query_row(
                            "SELECT config, enabled FROM user_channels WHERE kind='telegram'",
                            [],
                            |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
                        )
                        .ok())
                    })
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            authed(&st, "PUT", "/api/me/channels/telegram", &by_hand).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(rows(&st).await, None, "no row made");
        let cfg = r#"{"kind":"telegram","chat_id":"42","verified":true}"#;
        st.db
            .call(move |c| {
                c.execute(
                    "INSERT INTO user_channels(user_id, kind, config) SELECT id, 'telegram', ?1 FROM users",
                    [cfg],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            authed(&st, "PUT", "/api/me/channels/telegram", &by_hand).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(rows(&st).await, Some((cfg.into(), false)), "only enabled changed");
        assert_eq!(
            authed(&st, "DELETE", "/api/me/channels/telegram", "").await.0,
            StatusCode::NO_CONTENT
        );
        let audit: Vec<String> = st
            .db
            .call(|c| {
                let mut q = c.prepare("SELECT action FROM instance_audit WHERE action='telegram.unlink'")?;
                Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(audit, ["telegram.unlink"]);
    }

    #[tokio::test]
    async fn ldap_sign_in_syncs_membership_only_when_groups_are_mapped() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let synced = Arc::new(Mutex::new(Vec::<String>::new()));
        let s = synced.clone();
        let app = Router::new().route(
            "/members/{id}/sync",
            axum::routing::put(move |body: String| {
                let s = s.clone();
                async move {
                    s.lock().unwrap().push(body);
                    StatusCode::NO_CONTENT
                }
            }),
        );
        let listener = uds::bind_exclusive(&st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        st.db
            .call(|c| Ok(c.execute("UPDATE users SET directory=1", [])?))
            .await
            .unwrap();
        let ldap = |groups: Vec<crate::ldap::GroupRole>| crate::ldap::LdapConfig {
            url: "ldap://x".into(),
            starttls: false,
            bind_dn: "uid=hyperhq".into(),
            bind_password_file: "/dev/null".into(),
            base_dn: "ou=people".into(),
            mail_attribute: "mail".into(),
            name_attribute: "displayName".into(),
            uid_attribute: "uid".into(),
            id_attribute: "entryUUID".into(),
            admin_group: Some("cn=admins".into()),
            groups,
        };
        let du = || crate::ldap::DirUser {
            id: "id-ada".into(),
            uid: "ada".into(),
            email: "ada@example.org".into(),
            name: "Ada".into(),
            groups: vec!["cn=staff".into()],
        };
        // Only an admin group: the member must stay untouched (no `role: null` push).
        directory_login(&st, &ldap(vec![]), du()).await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(synced.lock().unwrap().is_empty(), "no push without mapped groups");
        let mapped = vec![crate::ldap::GroupRole {
            group: "cn=staff".into(),
            role: "member".into(),
        }];
        directory_login(&st, &ldap(mapped), du()).await.unwrap().unwrap();
        for _ in 0..100 {
            if !synced.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let seen = synced.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!(seen[0].contains("\"member\""), "{seen:?}");
    }

    #[tokio::test]
    async fn only_the_newest_role_push_of_a_person_goes_out() {
        let (old, lock) = role_sync_turn("rs-ada");
        let (new, same) = role_sync_turn("rs-ada");
        assert!(Arc::ptr_eq(&lock, &same), "one lock per person");
        assert!(new > old && role_sync_is_latest("rs-ada", new));
        assert!(
            !role_sync_is_latest("rs-ada", old),
            "the older sign-in's push is dropped"
        );
        let (bob, _) = role_sync_turn("rs-bob");
        assert!(role_sync_is_latest("rs-bob", bob), "people do not affect each other");
    }

    async fn send(router: Router, method: &str, uri: &str, body: &str) -> (StatusCode, serde_json::Value) {
        send_with(router, method, uri, body, &[("content-type", "application/json")])
            .await
            .0
    }

    pub(crate) async fn send_with(
        router: Router,
        method: &str,
        uri: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> ((StatusCode, serde_json::Value), HeaderMap) {
        use tower::ServiceExt;
        let mut req = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = router
            .oneshot(req.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let h = resp.headers().clone();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        ((status, serde_json::from_slice(&bytes).unwrap_or_default()), h)
    }

    /// Logs in as Ada and returns the cookie header value.
    pub(crate) async fn session(st: &Arc<FrontState>) -> String {
        let body = json!({"username": "ada", "password": PW}).to_string();
        let ((s, _), h) = send_with(
            public_router(st.clone()),
            "POST",
            "/auth/login",
            &body,
            &[("content-type", "application/json")],
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let set = h.get("set-cookie").unwrap().to_str().unwrap().to_owned();
        assert!(set.contains("HttpOnly") && set.contains("SameSite=Lax"), "{set}");
        set.split(';').next().unwrap().to_owned()
    }

    async fn authed(st: &Arc<FrontState>, method: &str, uri: &str, body: &str) -> (StatusCode, serde_json::Value) {
        let cookie = session(st).await;
        send_with(
            public_router(st.clone()),
            method,
            uri,
            body,
            &[("content-type", "application/json"), ("cookie", &cookie)],
        )
        .await
        .0
    }

    #[tokio::test]
    async fn people_manage_their_own_notification_channels() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let cookie = session(&st).await;
        let json_h = [("cookie", cookie.as_str()), ("content-type", "application/json")];
        let hook = json!({"channel": {"kind": "webhook", "url": "https://hooks.example.org/gh", "secret": "0123456789abcdef"}})
            .to_string();
        let put = |path: &'static str, body: String, h: Vec<(&'static str, String)>| {
            let st = st.clone();
            async move {
                let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
                send_with(public_router(st), "PUT", path, &body, &h).await.0.0
            }
        };
        let with = |extra: bool| {
            let mut h = vec![("cookie", cookie.clone())];
            if extra {
                h.push(("content-type", "application/json".to_owned()));
            }
            h
        };
        assert_eq!(
            put("/api/me/channels/webhook", hook.clone(), vec![]).await,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "JSON only (refused before the handler)"
        );
        assert_eq!(
            put(
                "/api/me/channels/webhook",
                hook.clone(),
                vec![("content-type", "application/json".to_owned())]
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            put("/api/me/channels/telegram", hook.clone(), with(true)).await,
            StatusCode::BAD_REQUEST,
            "kind and path differ"
        );
        let private =
            json!({"channel": {"kind": "webhook", "url": "https://127.0.0.1/h", "secret": "0123456789abcdef"}})
                .to_string();
        assert_eq!(
            put("/api/me/channels/webhook", private, with(true)).await,
            StatusCode::BAD_REQUEST,
            "no private addresses"
        );
        assert_eq!(
            put("/api/me/channels/webhook", hook, with(true)).await,
            StatusCode::NO_CONTENT
        );
        let ((s, list), _) = send_with(public_router(st.clone()), "GET", "/api/me/channels", "", &json_h).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(list["channels"][0]["url"], "https://hooks.example.org/gh");
        assert!(
            list["channels"][0].get("secret").is_none(),
            "the secret is write-only: {list}"
        );
        let ((s, _), _) = send_with(
            public_router(st.clone()),
            "DELETE",
            "/api/me/channels/webhook",
            "",
            &json_h,
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let ((_, list), _) = send_with(public_router(st.clone()), "GET", "/api/me/channels", "", &json_h).await;
        assert_eq!(list["channels"], json!([]));
        // The browser asks for the instance's push key before subscribing: an uncompressed P-256
        // point, base64url, the same on every call.
        let ((s, k), _) = send_with(public_router(st.clone()), "GET", "/api/push/key", "", &json_h).await;
        assert_eq!(s, StatusCode::OK);
        let key = k["key"].as_str().unwrap().to_owned();
        assert_eq!(key.len(), 87, "{key}");
        assert!(key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        let ((_, again), _) = send_with(public_router(st.clone()), "GET", "/api/push/key", "", &json_h).await;
        assert_eq!(again["key"], key);
        let ((s, _), _) = send_with(public_router(st), "GET", "/api/push/key", "", &[]).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn login_sets_session_cookie_and_me_works() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let cookie = session(&st).await;
        let ((s, me), _) = send_with(public_router(st.clone()), "GET", "/auth/me", "", &[("cookie", &cookie)]).await;
        assert_eq!((s, me["user"]["username"].clone()), (StatusCode::OK, json!("ada")));
        let ((s, _), _) = send_with(
            public_router(st.clone()),
            "POST",
            "/auth/logout",
            "",
            &[("cookie", &cookie)],
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "a cross-site form cannot log people out");
        let ((s, _), _) = send_with(
            public_router(st.clone()),
            "POST",
            "/auth/logout",
            "",
            &[("cookie", &cookie), ("content-type", "application/json")],
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let ((s, _), _) = send_with(public_router(st), "GET", "/auth/me", "", &[("cookie", &cookie)]).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn wrong_password_and_unknown_username_look_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let a = send(
            public_router(st.clone()),
            "POST",
            "/auth/login",
            r#"{"username":"ada","password":"nope"}"#,
        )
        .await;
        let b = send(
            public_router(st),
            "POST",
            "/auth/login",
            r#"{"username":"bob","password":"nope"}"#,
        )
        .await;
        assert_eq!(a, b);
        assert_eq!(a.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn failed_logins_of_local_accounts_take_the_floor_too() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let started = std::time::Instant::now();
        let (s, _) = send(
            public_router(st),
            "POST",
            "/auth/login",
            r#"{"username":"ada","password":"nope"}"#,
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        assert!(started.elapsed() >= FAILED_LOGIN_FLOOR, "{:?}", started.elapsed());
    }

    /// LLDAP's built-in `admin` is not the local `admin`: the login lands on the local account
    /// and never reaches the directory, while other directory people still sign in.
    #[tokio::test]
    async fn the_local_admin_shadows_the_directory_admin() {
        use crate::ldap::tests::fake;
        let dir = tempfile::tempdir().unwrap();
        let pw_file = dir.path().join("svc");
        std::fs::write(&pw_file, "svc-secret").unwrap();
        let person = |dn, id, uid, password| fake::Person {
            dn,
            id,
            uid,
            mail: "lldap@example.org",
            name: "Directory person",
            password,
            groups: &[],
        };
        let url = fake::serve(
            ("uid=hyperhq", "svc-secret"),
            vec![
                person("uid=admin,ou=people", "id-admin", "admin", "lldap admin pw"),
                person("uid=grace,ou=people", "id-grace", "grace", "grace pw"),
            ],
        )
        .await;
        let mut c = cfg(dir.path());
        c.ldap = Some(
            toml::from_str(&format!(
                "url = {url:?}\nbind_dn = \"uid=hyperhq\"\nbind_password_file = {pw_file:?}\nbase_dn = \"ou=people\""
            ))
            .unwrap(),
        );
        add_user(&c, "admin", "root@example.org", "Admin", PW, true).unwrap();
        let db = open_instance(&c).unwrap();
        let st = Arc::new(FrontState::new(c, db).unwrap());
        let login = |username: &str, password: &str| {
            let body = json!({"username": username, "password": password}).to_string();
            let st = st.clone();
            async move {
                send_with(
                    public_router(st),
                    "POST",
                    "/auth/login",
                    &body,
                    &[("content-type", "application/json")],
                )
                .await
            }
        };
        let id = |r: ((StatusCode, serde_json::Value), HeaderMap)| {
            assert_eq!(r.0.0, StatusCode::OK, "{}", r.0.1);
            r.0.1["user"]["id"].as_str().unwrap().to_owned()
        };
        assert_eq!(login("admin", "lldap admin pw").await.0.0, StatusCode::UNAUTHORIZED);
        let grace = id(login("grace", "grace pw").await);
        assert_eq!(
            id(login("grace", "grace pw").await),
            grace,
            "a bound account signs in again"
        );
        let ((s, _), h) = login("admin", PW).await;
        assert_eq!(s, StatusCode::OK);
        let cookie = h
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let ((_, users), _) = send_with(
            public_router(st.clone()),
            "GET",
            "/api/users",
            "",
            &[("cookie", &cookie)],
        )
        .await;
        let mut names: Vec<&str> = users
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["username"].as_str().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["admin", "grace"], "{users}");
        // The LLDAP admin bound under a fallback name: found by its id, not by the username.
        let du = crate::ldap::DirUser {
            id: "id-admin".into(),
            uid: "admin".into(),
            email: "lldap@example.org".into(),
            name: "Directory person".into(),
            groups: vec![],
        };
        let c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        let bound = auth::directory_user(&c, &du, None).unwrap().unwrap();
        assert_eq!(bound.username, "admin-2");
        assert_eq!(id(login("admin-2", "lldap admin pw").await), bound.id);
    }

    #[tokio::test]
    async fn spelling_a_login_differently_does_not_reset_the_throttle() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        for _ in 0..5 {
            send(
                public_router(st.clone()),
                "POST",
                "/auth/login",
                r#"{"username":"ada","password":"nope"}"#,
            )
            .await;
        }
        let (s, _) = send(
            public_router(st),
            "POST",
            "/auth/login",
            r#"{"username":" ADA","password":"nope"}"#,
        )
        .await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn instance_admins_manage_users() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let ada = session(&st).await;
        let ((s, _), _) = send_with(public_router(st.clone()), "GET", "/api/users", "", &[("cookie", &ada)]).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "Ada is not an instance admin");
        add_user(&st.cfg, "root", "root@example.org", "Root", PW, true).unwrap();
        let body = json!({"username": "root", "password": PW}).to_string();
        let ((_, _), h) = send_with(
            public_router(st.clone()),
            "POST",
            "/auth/login",
            &body,
            &[("content-type", "application/json")],
        )
        .await;
        let root = h
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let hdrs = [("cookie", root.as_str()), ("content-type", "application/json")];
        let ((s, users), _) = send_with(public_router(st.clone()), "GET", "/api/users", "", &hdrs).await;
        assert_eq!((s, users.as_array().unwrap().len()), (StatusCode::OK, 2));
        let new =
            json!({"username": "bea", "email": "bea@example.org", "name": "Bea", "password": "a long first password"})
                .to_string();
        let ((s, u), _) = send_with(public_router(st.clone()), "POST", "/api/users", &new, &hdrs).await;
        assert_eq!(s, StatusCode::CREATED, "{u}");
        let bea = format!("/api/users/{}", u["user"]["id"].as_str().unwrap());
        let reset = r#"{"password":"set by the admin"}"#;
        let ((s, _), _) = send_with(public_router(st.clone()), "PATCH", &bea, reset, &hdrs).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let login = json!({"username": "bea", "password": "set by the admin"}).to_string();
        let ((s, _), _) = send_with(
            public_router(st.clone()),
            "POST",
            "/auth/login",
            &login,
            &[("content-type", "application/json")],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "an admin reset the password");
        let ((_, me), _) = send_with(public_router(st.clone()), "GET", "/auth/me", "", &hdrs).await;
        let own = format!("/api/users/{}", me["user"]["id"].as_str().unwrap());
        let ((s, _), _) = send_with(public_router(st.clone()), "PATCH", &own, reset, &hdrs).await;
        assert_eq!(
            s,
            StatusCode::BAD_REQUEST,
            "an admin's own password needs the current one"
        );
        let own_rename = r#"{"username":"Rootie"}"#;
        let ((s, _), _) = send_with(public_router(st.clone()), "PATCH", &own, own_rename, &hdrs).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let ((_, me), _) = send_with(public_router(st.clone()), "GET", "/auth/me", "", &hdrs).await;
        assert_eq!(me["user"]["username"], "rootie");
        let ada_id = users
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["username"] == "ada")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let ((s, _), _) = send_with(
            public_router(st.clone()),
            "PATCH",
            &format!("/api/users/{ada_id}"),
            r#"{"disabled":true}"#,
            &hdrs,
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let ((s, _), _) = send_with(public_router(st), "GET", "/auth/me", "", &[("cookie", &ada)]).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "disabling logs out");
    }

    /// Signs in; the status, the body and the session cookie (if any).
    async fn sign_in(st: &Arc<FrontState>, username: &str, password: &str) -> (StatusCode, serde_json::Value, String) {
        let body = json!({"username": username, "password": password}).to_string();
        let ((s, v), h) = send_with(
            public_router(st.clone()),
            "POST",
            "/auth/login",
            &body,
            &[("content-type", "application/json")],
        )
        .await;
        let cookie = h
            .get("set-cookie")
            .map(|c| c.to_str().unwrap().split(';').next().unwrap().to_owned())
            .unwrap_or_default();
        (s, v, cookie)
    }

    #[tokio::test]
    async fn instance_admins_see_who_is_missing_from_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let ada = session(&st).await;
        add_user(&st.cfg, "root", "root@example.org", "Root", PW, true).unwrap();
        let c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        c.execute(
            "UPDATE users SET directory=1, directory_id='id-ada', directory_missing=1 WHERE username='ada'",
            [],
        )
        .unwrap();
        let root = sign_in(&st, "root", PW).await.2;
        let ((s, users), _) = send_with(public_router(st.clone()), "GET", "/api/users", "", &[("cookie", &root)]).await;
        assert_eq!(s, StatusCode::OK);
        let missing = |name: &str| {
            users
                .as_array()
                .unwrap()
                .iter()
                .find(|u| u["username"] == name)
                .unwrap()["directory_missing"]
                .clone()
        };
        assert_eq!((missing("ada"), missing("root")), (json!(true), json!(false)));
        let ((s, v), _) = send_with(public_router(st), "GET", "/api/users", "", &[("cookie", &ada)]).await;
        assert!(
            s != StatusCode::OK && !v.to_string().contains("directory_missing"),
            "{s} {v}"
        );
    }

    #[tokio::test]
    async fn an_account_turned_local_signs_in_even_if_it_was_missing() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        add_user(&st.cfg, "root", "root@example.org", "Root", PW, true).unwrap();
        let c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        // Ada came from the directory, and the presence job no longer finds her entry.
        c.execute(
            "UPDATE users SET directory=1, directory_id='id-ada', directory_missing=1 WHERE username='ada'",
            [],
        )
        .unwrap();
        let ada: String = c
            .query_row("SELECT id FROM users WHERE username='ada'", [], |r| r.get(0))
            .unwrap();
        let root = sign_in(&st, "root", PW).await.2;
        let hdrs = [("cookie", root.as_str()), ("content-type", "application/json")];
        let local = r#"{"directory":false,"password":"set by the admin"}"#;
        let ((s, v), _) = send_with(
            public_router(st.clone()),
            "PATCH",
            &format!("/api/users/{ada}"),
            local,
            &hdrs,
        )
        .await;
        assert_eq!(
            s,
            StatusCode::NO_CONTENT,
            "turned local and given a password at once: {v}"
        );
        let (s, _, cookie) = sign_in(&st, "ada", "set by the admin").await;
        assert_eq!(s, StatusCode::OK);
        let ((s, _), _) = send_with(public_router(st), "GET", "/auth/me", "", &[("cookie", &cookie)]).await;
        assert_eq!(s, StatusCode::OK, "a local account is no business of the presence job");
    }

    #[tokio::test]
    async fn marking_an_account_again_relinks_a_recreated_entry() {
        use crate::ldap::tests::fake;
        let dir = tempfile::tempdir().unwrap();
        let pw_file = dir.path().join("svc");
        std::fs::write(&pw_file, "svc-secret").unwrap();
        // Grace's entry was deleted and recreated: it has a new id.
        let url = fake::serve(
            ("uid=hyperhq", "svc-secret"),
            vec![fake::Person {
                dn: "uid=grace,ou=people",
                id: "id-new",
                uid: "grace",
                mail: "grace@example.org",
                name: "Grace",
                password: "grace pw",
                groups: &[],
            }],
        )
        .await;
        let mut c = cfg(dir.path());
        c.ldap = Some(
            toml::from_str(&format!(
                "url = {url:?}\nbind_dn = \"uid=hyperhq\"\nbind_password_file = {pw_file:?}\nbase_dn = \"ou=people\""
            ))
            .unwrap(),
        );
        add_user(&c, "root", "root@example.org", "Root", PW, true).unwrap();
        let grace = add_user(&c, "grace", "grace@example.org", "Grace", PW, false).unwrap();
        let db = open_instance(&c).unwrap();
        let st = Arc::new(FrontState::new(c, db).unwrap());
        let conn = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        conn.execute(
            "UPDATE users SET directory=1, directory_id='id-old' WHERE id=?1",
            [&grace],
        )
        .unwrap();
        assert_eq!(sign_in(&st, "grace", "grace pw").await.0, StatusCode::UNAUTHORIZED);
        let root = sign_in(&st, "root", PW).await.2;
        let hdrs = [("cookie", root.as_str()), ("content-type", "application/json")];
        for body in [r#"{"directory":false}"#, r#"{"directory":true}"#] {
            let ((s, _), _) = send_with(
                public_router(st.clone()),
                "PATCH",
                &format!("/api/users/{grace}"),
                body,
                &hdrs,
            )
            .await;
            assert_eq!(s, StatusCode::NO_CONTENT);
        }
        let (s, v, _) = sign_in(&st, "grace", "grace pw").await;
        assert_eq!(
            (s, v["user"]["id"].as_str()),
            (StatusCode::OK, Some(grace.as_str())),
            "{v}"
        );
        let linked: String = conn
            .query_row("SELECT directory_id FROM users WHERE id=?1", [&grace], |r| r.get(0))
            .unwrap();
        assert_eq!(linked, "id-new");
    }

    #[tokio::test]
    async fn people_change_their_own_password() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let (here, elsewhere) = (session(&st).await, session(&st).await);
        let change = |current: &str, new: &str| json!({"current": current, "new": new}).to_string();
        let post = |body: String| {
            let (st, here) = (st.clone(), here.clone());
            async move {
                let hdrs = [("cookie", here.as_str()), ("content-type", "application/json")];
                send_with(public_router(st), "POST", "/auth/password", &body, &hdrs)
                    .await
                    .0
                    .0
            }
        };
        assert_eq!(
            post(change("wrong password!", "a brand new password")).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(post(change(PW, "short")).await, StatusCode::BAD_REQUEST);
        assert_eq!(post(change(PW, "a brand new password")).await, StatusCode::NO_CONTENT);
        let me = |cookie: String| {
            let st = st.clone();
            async move {
                send_with(public_router(st), "GET", "/auth/me", "", &[("cookie", &cookie)])
                    .await
                    .0
                    .0
            }
        };
        assert_eq!(me(here.clone()).await, StatusCode::OK, "this session stays");
        assert_eq!(me(elsewhere).await, StatusCode::UNAUTHORIZED, "other sessions end");
        let login = |pw: &str| {
            let (st, body) = (st.clone(), json!({"username": "ada", "password": pw}).to_string());
            async move {
                send_with(
                    public_router(st),
                    "POST",
                    "/auth/login",
                    &body,
                    &[("content-type", "application/json")],
                )
                .await
                .0
                .0
            }
        };
        assert_eq!(login(PW).await, StatusCode::UNAUTHORIZED);
        assert_eq!(login("a brand new password").await, StatusCode::OK);
    }

    #[tokio::test]
    async fn api_requires_auth() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), true);
        assert_eq!(
            send(public_router(st.clone()), "GET", "/api/company/tasks/t1", "")
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(public_router(st.clone()), "GET", "/api/company/me", "").await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(public_router(st), "GET", "/api/company/tasks/t1", "").await.0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn client_identity_headers_are_stripped() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), true);
        let cookie = session(&st).await;
        let ((s, v), _) = send_with(
            public_router(st),
            "GET",
            "/api/company/echo",
            "",
            &[
                ("cookie", &cookie),
                ("x-hyperhq-user-id", "forged"),
                ("x-hyperhq-instance-admin", "1"),
            ],
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_ne!(v["user"], "forged");
        assert_eq!(v["admin"], "0");
    }

    /// File uploads: raw bytes pass for `PUT` only, which a browser preflights cross-site.
    #[test]
    fn raw_bytes_are_a_write_only_for_put_from_this_origin() {
        let headers = |origin: &str| {
            let mut h = HeaderMap::new();
            h.insert("content-type", HeaderValue::from_static("application/octet-stream"));
            h.insert("host", HeaderValue::from_static("ghq.local"));
            h.insert("origin", HeaderValue::from_str(origin).unwrap());
            h
        };
        assert!(csrf_ok(&Method::PUT, &headers("https://ghq.local")));
        assert!(!csrf_ok(&Method::PUT, &headers("https://evil.example")));
        for m in [Method::POST, Method::PATCH, Method::DELETE] {
            assert!(!csrf_ok(&m, &headers("https://ghq.local")), "{m}");
        }
    }

    #[tokio::test]
    async fn cookie_writes_need_json_and_same_origin() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), true);
        let cookie = session(&st).await;
        let post = |hdrs: Vec<(&'static str, String)>| {
            let st = st.clone();
            let cookie = cookie.clone();
            async move {
                let mut h: Vec<(&str, &str)> = vec![("cookie", cookie.as_str())];
                h.extend(hdrs.iter().map(|(k, v)| (*k, v.as_str())));
                send_with(public_router(st), "POST", "/api/company/echo", "{}", &h)
                    .await
                    .0
                    .0
            }
        };
        assert_eq!(
            post(vec![("content-type", "text/plain".into())]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post(vec![
                ("content-type", "application/json".into()),
                ("origin", "https://evil.example".into()),
                ("host", "ghq.local".into())
            ])
            .await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post(vec![
                ("content-type", "application/json".into()),
                ("origin", "https://ghq.local".into()),
                ("host", "ghq.local".into())
            ])
            .await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn bearer_key_passes_through_to_matching_company_only() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), true);
        let ((s, v), _) = send_with(
            public_router(st.clone()),
            "POST",
            "/api/company/echo",
            "{}",
            &[("authorization", "Bearer ghq_sk_one_abc")],
        )
        .await;
        assert_eq!((s, v["auth"].clone()), (StatusCode::OK, json!("Bearer ghq_sk_one_abc")));
        let ((s, _), _) = send_with(
            public_router(st),
            "GET",
            "/api/company/echo",
            "",
            &[("authorization", "Bearer ghq_sk_two_abc")],
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn workers_learn_the_hash_and_their_cli() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let (s, v) = send(internal(st.clone()), "GET", "/internal/companies/one/link", "").await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            v["front_auth_hash"],
            json!(auth::sha256_hex(&st.secret)),
            "workers learn only the hash"
        );
        assert_eq!(v["cli_path"], json!(null), "no CLI installed yet");
        let (s, _) = send(internal(st), "GET", "/internal/companies/two/link", "").await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn health_degraded_when_worker_down() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        let (s, h) = send(public_router(st.clone()), "GET", "/health", "").await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{h}");
        assert_eq!(h["worker"]["reachable"], false);
        assert_eq!(h["problems"], json!(["worker_unreachable"]));
        assert!(h["worker"].get("company").is_none(), "the name is never shown: {h}");
        fake_worker(st.cfg.worker_socket("one"), true);
        let (s, h) = send(public_router(st), "GET", "/health", "").await;
        assert_eq!(s, StatusCode::OK, "{h}");
        assert_eq!(h["worker"]["reachable"], true);
        assert_eq!(h["problems"], json!([]));
        assert!(h["worker"].get("company").is_none(), "{h}");
    }

    #[tokio::test]
    async fn health_degraded_when_scheduler_stalls() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), false);
        let (s, h) = send(public_router(st), "GET", "/health", "").await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(h["problems"], json!(["scheduler_stale"]));
    }

    #[tokio::test]
    async fn health_degraded_when_sandbox_is_not_bwrap() {
        for sandbox in [json!("off"), json!(null)] {
            let dir = tempfile::tempdir().unwrap();
            let st = state(dir.path()).await;
            fake_worker_health(
                st.cfg.worker_socket("one"),
                json!({"last_tick_ms": now_ms(), "front_linked": true, "sandbox": sandbox}),
            );
            let (s, h) = send(public_router(st), "GET", "/health", "").await;
            assert_eq!(
                (s, h["problems"].clone()),
                (StatusCode::SERVICE_UNAVAILABLE, json!(["sandbox_off"])),
                "{h}"
            );
        }
    }

    #[tokio::test]
    async fn health_without_company() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_without_company(dir.path()).await;
        let (s, h) = send(public_router(st), "GET", "/health", "").await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            (h["status"].clone(), h["worker"].clone(), h["problems"].clone()),
            (json!("degraded"), json!(null), json!(["no_company"]))
        );
    }

    #[tokio::test]
    async fn proxy_forwards_to_worker_socket() {
        let dir = tempfile::tempdir().unwrap();
        let st = state(dir.path()).await;
        fake_worker(st.cfg.worker_socket("one"), true);
        let (s, v) = authed(&st, "GET", "/api/company/tasks/t1", "").await;
        assert_eq!((s, v), (StatusCode::OK, json!({"id": "t1"})));
        let cookie = session(&st).await;
        let (_, h) = send_with(
            public_router(st.clone()),
            "GET",
            "/api/company/tasks/t1",
            "",
            &[("cookie", &cookie)],
        )
        .await;
        assert_eq!(
            h.get("x-hyperhq-version").unwrap(),
            env!("CARGO_PKG_VERSION"),
            "the web UI's reload hint reads it"
        );
        let (_, h) = send_with(public_router(st.clone()), "GET", "/health", "", &[]).await;
        assert!(h.get("x-hyperhq-version").is_none(), "no version before the login");
        let (s, v) = authed(&st, "GET", "/api/company/tasks/Bericht%20Q3%3F%C3%BC.md", "").await;
        assert_eq!(
            (s, v),
            (StatusCode::OK, json!({"id": "Bericht Q3?ü.md"})),
            "encoded names reach the worker intact"
        );
        for path in [
            "/api/company/tasks/%2e%2e/internal/routines/r/webhook",
            "/api/company/%69nternal/routines/r/webhook",
        ] {
            assert_eq!(authed(&st, "POST", path, "{}").await.0, StatusCode::NOT_FOUND, "{path}");
        }
        for path in [
            "/api/company/internal/routines/r/webhook",
            "/api/company//internal/routines/r/webhook",
            "/api/company/tasks/../internal/routines/r/webhook",
        ] {
            assert_eq!(authed(&st, "POST", path, "{}").await.0, StatusCode::NOT_FOUND, "{path}");
        }
    }
}
