//! Notification transports an instance admin sets on the System page (spec §12): the public URL
//! for links, the Telegram bot token and SMTP. Rows live in `instance.db`, secrets sealed with
//! `data_dir/instance.key` and never sent back. `hyperhq.toml` wins for every part it sets; those
//! parts are read-only here. A change reaches the notifier at once, without a restart.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::Config;
use crate::db::{INSTANCE_MIGRATIONS, now_ms, open};
use crate::front::{FrontState, error};
use crate::notify::{Smtp, smtp_transport};
use crate::system::admin;
use crate::worker::secrets::Vault;

const PARTS: [&str; 3] = ["public_url", "telegram", "smtp"];

/// The settings stored here, secrets decrypted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stored {
    pub public_url: Option<String>,
    pub telegram_token: Option<String>,
    pub smtp: Option<StoredSmtp>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredSmtp {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub from: String,
}

impl StoredSmtp {
    pub fn transport(&self) -> anyhow::Result<Smtp> {
        let login = self.username.clone().zip(self.password.clone());
        smtp_transport(&self.host, self.port, login, &self.from)
    }
}

pub fn key_path(cfg: &Config) -> PathBuf {
    cfg.data_dir.join("instance.key")
}

/// A stored row as it is in the database.
struct Row {
    part: String,
    config: Value,
    sealed: Option<(Vec<u8>, Vec<u8>)>,
    updated_ms: i64,
    updated_by: String,
}

fn rows(c: &Connection) -> anyhow::Result<Vec<Row>> {
    // `updated_by` as the person's username where it is one.
    let mut q = c.prepare(
        "SELECT part, config, nonce, secret, updated_ms,
                COALESCE((SELECT username FROM users WHERE 'human:' || users.id = updated_by), updated_by)
         FROM notify_settings",
    )?;
    let rows = q
        .query_map([], |r| {
            let (nonce, secret): (Option<Vec<u8>>, Option<Vec<u8>>) = (r.get(2)?, r.get(3)?);
            Ok(Row {
                part: r.get(0)?,
                config: serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default(),
                sealed: nonce.zip(secret),
                updated_ms: r.get(4)?,
                updated_by: r.get(5)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

fn aad(part: &str) -> String {
    format!("notify:{part}")
}

/// Decrypts the stored settings. A row that cannot be read is logged and left out.
pub fn load(c: &Connection, vault: &Vault) -> anyhow::Result<Stored> {
    let mut s = Stored::default();
    for row in rows(c)? {
        let secret = match &row.sealed {
            Some((nonce, ct)) => match vault.unseal(&aad(&row.part), nonce, ct) {
                Ok(v) => Some(v),
                Err(e) => {
                    tracing::warn!("notify setting {} left out: {e:#}", row.part);
                    continue;
                }
            },
            None => None,
        };
        let text = |k: &str| row.config[k].as_str().map(str::to_owned);
        match row.part.as_str() {
            "public_url" => s.public_url = text("url"),
            "telegram" => s.telegram_token = secret,
            "smtp" => {
                s.smtp = (|| {
                    Some(StoredSmtp {
                        host: text("host")?,
                        port: u16::try_from(row.config["port"].as_u64()?).ok()?,
                        username: text("username"),
                        password: secret,
                        from: text("from")?,
                    })
                })()
            }
            _ => {}
        }
    }
    Ok(s)
}

/// The stored settings at front start. Never fails the start: an admin fixes a broken row in the UI.
pub fn load_at_start(cfg: &Config) -> Stored {
    let res = (|| {
        let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
        load(&c, &Vault::open(&key_path(cfg))?)
    })();
    res.unwrap_or_else(|e| {
        tracing::warn!("stored notification settings left out: {e:#}");
        Stored::default()
    })
}

// ---- routes -------------------------------------------------------------------------------------

type S = State<Arc<FrontState>>;

pub fn routes() -> Router<Arc<FrontState>> {
    Router::new()
        .route("/api/system/notify", get(overview))
        .route("/api/system/notify/{part}", put(put_part).delete(remove))
}

fn internal(e: anyhow::Error) -> Response {
    tracing::error!("notify settings: {e:#}");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

/// Whether `hyperhq.toml` sets `part`.
fn in_file(st: &FrontState, part: &str) -> bool {
    let (url, telegram, smtp) = st.notifier.from_file();
    match part {
        "public_url" => url,
        "telegram" => telegram,
        _ => smtp,
    }
}

/// Whether the notifier has `part` now, from the file or from here.
fn in_use(st: &FrontState, part: &str) -> bool {
    match part {
        "public_url" => st.notifier.public_url().is_some(),
        "telegram" => st.notifier.available().contains(&"telegram"),
        _ => st.notifier.available().contains(&"email"),
    }
}

/// Each part: where it comes from, whether it is set, its plain settings. Secrets only as set/not set.
async fn overview(State(st): S, headers: HeaderMap) -> Response {
    if let Err(r) = admin(&st, &Method::GET, &headers).await {
        return *r;
    }
    let rows = match st.db.call(|c| rows(c)).await {
        Ok(r) => r,
        Err(e) => return internal(e),
    };
    let row = |p: &str| rows.iter().find(|r| r.part == p);
    let mut out = serde_json::Map::new();
    for part in PARTS {
        let file = in_file(&st, part);
        let mut v = match (file, part) {
            (true, "public_url") => json!({"url": st.notifier.public_url()}),
            (true, "smtp") => {
                let s = st.cfg.notify.smtp.as_ref();
                json!({"host": s.map(|s| &s.host), "port": s.map(|s| s.port), "username": s.and_then(|s| s.username.as_ref()),
                       "from": s.map(|s| &s.from), "password": s.is_some_and(|s| s.password_file.is_some())})
            }
            (true, _) => json!({}),
            (false, _) => match row(part) {
                Some(r) => {
                    let mut v = r.config.clone();
                    if part == "smtp" {
                        v["password"] = json!(r.sealed.is_some());
                    }
                    v["updated_ms"] = json!(r.updated_ms);
                    v["updated_by"] = json!(r.updated_by);
                    v
                }
                None => json!({}),
            },
        };
        v["file"] = json!(file);
        // What the notifier uses: a row that no longer decrypts counts as not set.
        v["set"] = json!(in_use(&st, part));
        out.insert(part.to_owned(), v);
    }
    Json(Value::Object(out)).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UrlBody {
    url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenBody {
    token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SmtpBody {
    host: String,
    port: u16,
    #[serde(default)]
    username: Option<String>,
    /// Left out: the stored password stays.
    #[serde(default)]
    password: Option<String>,
    from: String,
}

/// What a write stores: plain settings, the secret, and the audit detail (never the secret).
struct Change {
    config: Value,
    secret: Option<String>,
    detail: Value,
}

fn check_url(url: &str) -> anyhow::Result<String> {
    let url = url.trim().trim_end_matches('/');
    let u = reqwest::Url::parse(url).context("not a URL")?;
    anyhow::ensure!(
        matches!(u.scheme(), "https" | "http") && u.host_str().is_some_and(|h| !h.is_empty()),
        "the public URL is http(s)://host, e.g. https://hyperhq.example.ts.net"
    );
    anyhow::ensure!(
        u.query().is_none() && u.fragment().is_none() && url.len() <= 500,
        "the public URL is the address of the UI, without ? or #"
    );
    Ok(url.to_owned())
}

/// `123456:ABC-…` as BotFather hands it out.
fn check_token(token: &str) -> anyhow::Result<String> {
    let token = token.trim();
    let ok = token.split_once(':').is_some_and(|(id, key)| {
        !id.is_empty()
            && id.len() <= 20
            && id.chars().all(|c| c.is_ascii_digit())
            && (20..=100).contains(&key.len())
            && key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    });
    anyhow::ensure!(ok, "not a bot token: BotFather's looks like 123456789:AAE…");
    Ok(token.to_owned())
}

/// Validates a write; `current` is what is stored now (the SMTP password may be kept).
fn change(part: &str, body: Value, current: &Stored) -> anyhow::Result<Change> {
    let bad = |e: serde_json::Error| anyhow::anyhow!("{e}");
    match part {
        "public_url" => {
            let b: UrlBody = serde_json::from_value(body).map_err(bad)?;
            let url = check_url(&b.url)?;
            Ok(Change {
                config: json!({ "url": url }),
                secret: None,
                detail: json!({ "url": url }),
            })
        }
        "telegram" => {
            let b: TokenBody = serde_json::from_value(body).map_err(bad)?;
            Ok(Change {
                config: json!({}),
                secret: Some(check_token(&b.token)?),
                detail: json!({}),
            })
        }
        "smtp" => {
            let b: SmtpBody = serde_json::from_value(body).map_err(bad)?;
            let host = b.host.trim().to_owned();
            anyhow::ensure!(
                !host.is_empty()
                    && host.len() <= 253
                    && host
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')),
                "the SMTP host is a host name, e.g. smtp.example.org"
            );
            anyhow::ensure!(b.port > 0, "the SMTP port is a number, usually 587");
            let username = b.username.map(|u| u.trim().to_owned()).filter(|u| !u.is_empty());
            let new_pw = b.password.filter(|p| !p.is_empty());
            let password = match (&username, new_pw.clone()) {
                (None, _) => None,
                (Some(_), Some(p)) => Some(p),
                (Some(_), None) => Some(
                    current
                        .smtp
                        .as_ref()
                        .and_then(|s| s.password.clone())
                        .context("enter the password for this username")?,
                ),
            };
            let s = StoredSmtp {
                host,
                port: b.port,
                username,
                password,
                from: b.from.trim().to_owned(),
            };
            s.transport()?;
            let pw = match (&s.password, new_pw) {
                (None, _) => "none",
                (Some(_), Some(_)) => "changed",
                (Some(_), None) => "kept",
            };
            let config = json!({"host": s.host, "port": s.port, "username": s.username, "from": s.from});
            let mut detail = config.clone();
            detail["password"] = json!(pw);
            Ok(Change {
                config,
                secret: s.password,
                detail,
            })
        }
        _ => anyhow::bail!("no such setting"),
    }
}

/// A refused write, told to the admin as it is.
struct Refused(anyhow::Error);

/// Writes or removes a part with its audit entry and returns what is stored afterwards.
fn write(
    c: &mut Connection,
    key: &Path,
    part: &str,
    body: Option<Value>,
    actor: &str,
) -> anyhow::Result<Result<Stored, Refused>> {
    let vault = Vault::open(key)?;
    let tx = c.transaction()?;
    match body {
        Some(body) => {
            let ch = match change(part, body, &load(&tx, &vault)?) {
                Ok(ch) => ch,
                Err(e) => return Ok(Err(Refused(e))),
            };
            let sealed = ch.secret.map(|s| vault.seal(&aad(part), &s)).transpose()?;
            tx.execute(
                "INSERT INTO notify_settings(part, config, nonce, secret, updated_ms, updated_by) VALUES(?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(part) DO UPDATE SET config=?2, nonce=?3, secret=?4, updated_ms=?5, updated_by=?6",
                params![
                    part,
                    ch.config.to_string(),
                    sealed.as_ref().map(|(n, _)| &n[..]),
                    sealed.as_ref().map(|(_, ct)| ct),
                    now_ms(),
                    actor
                ],
            )?;
            audit(&tx, actor, "notify.set", part, &ch.detail)?;
        }
        None => {
            if tx.execute("DELETE FROM notify_settings WHERE part=?1", [part])? > 0 {
                audit(&tx, actor, "notify.remove", part, &json!({}))?;
            }
        }
    }
    let stored = load(&tx, &vault)?;
    tx.commit()?;
    Ok(Ok(stored))
}

fn audit(c: &Connection, actor: &str, action: &str, part: &str, detail: &Value) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, ?3, ?4, ?5)",
        params![now_ms(), actor, action, part, detail.to_string()],
    )?;
    Ok(())
}

async fn apply(st: Arc<FrontState>, headers: HeaderMap, method: Method, part: String, body: Option<Value>) -> Response {
    let actor = match admin(&st, &method, &headers).await {
        Ok(a) => a,
        Err(r) => return *r,
    };
    if !PARTS.contains(&part.as_str()) {
        return error(StatusCode::NOT_FOUND, "no such setting");
    }
    if in_file(&st, &part) {
        return error(
            StatusCode::CONFLICT,
            "set in hyperhq.toml, which takes precedence: change or remove it there",
        );
    }
    let key = key_path(&st.cfg);
    let st2 = st.clone();
    // Reloaded under the database lock, so two writes reach the notifier in their order.
    let res = st
        .db
        .call(move |c| {
            let r = write(c, &key, &part, body, &actor)?;
            Ok(r.map(|stored| st2.notifier.reload(&stored)))
        })
        .await;
    match res {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(Refused(e))) => error(StatusCode::BAD_REQUEST, &format!("{e:#}")),
        Err(e) => internal(e),
    }
}

async fn put_part(
    State(st): S,
    headers: HeaderMap,
    UrlPath(part): UrlPath<String>,
    Json(body): Json<Value>,
) -> Response {
    apply(st, headers, Method::PUT, part, Some(body)).await
}

async fn remove(State(st): S, headers: HeaderMap, UrlPath(part): UrlPath<String>) -> Response {
    apply(st, headers, Method::DELETE, part, None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::tests::{call, cfg, front, login};

    const TOKEN: &str = "123456789:AAE-secret_token_value_xyz";

    fn audit_rows(st: &FrontState) -> Vec<(String, String, String)> {
        let c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        let mut q = c
            .prepare("SELECT action, target, detail FROM instance_audit WHERE action LIKE 'notify.%' ORDER BY rowid")
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[tokio::test]
    async fn admins_set_transports_that_work_at_once_and_stay_secret() {
        let dir = tempfile::tempdir().unwrap();
        let st = front(cfg(dir.path(), "")).await;
        let bob = login(&st, "bob").await;
        let put_token = json!({ "token": TOKEN }).to_string();
        let r = call(&st, &bob, "PUT", "/api/system/notify/telegram", &put_token).await;
        assert_eq!(r.0, StatusCode::FORBIDDEN);
        let ada = login(&st, "ada").await;
        let (s, v) = call(&st, &ada, "PUT", "/api/system/notify/telegram", r#"{"token":"nope"}"#).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        assert!(!st.notifier.available().contains(&"telegram"));

        let r = call(&st, &ada, "PUT", "/api/system/notify/telegram", &put_token).await;
        assert_eq!(r.0, StatusCode::NO_CONTENT);
        assert!(st.notifier.available().contains(&"telegram"), "no restart needed");

        let smtp = json!({"host": "smtp.example.org", "port": 587, "username": "hq", "password": "pw-1234567", "from": "HyperHQ <hq@example.org>"});
        let r = call(&st, &ada, "PUT", "/api/system/notify/smtp", &smtp.to_string()).await;
        assert_eq!(r.0, StatusCode::NO_CONTENT, "{}", r.1);
        // Saving again without the password keeps it.
        let mut again = smtp.clone();
        again.as_object_mut().unwrap().remove("password");
        again["port"] = json!(2525);
        let r = call(&st, &ada, "PUT", "/api/system/notify/smtp", &again.to_string()).await;
        assert_eq!(r.0, StatusCode::NO_CONTENT, "{}", r.1);
        let bad = json!({"host": "smtp.example.org", "port": 587, "from": "not a mailbox"});
        let r = call(&st, &ada, "PUT", "/api/system/notify/smtp", &bad.to_string()).await;
        assert_eq!(r.0, StatusCode::BAD_REQUEST);
        assert!(st.notifier.available().contains(&"email"));

        let r = call(
            &st,
            &ada,
            "PUT",
            "/api/system/notify/public_url",
            r#"{"url":"https://hq.example.org/"}"#,
        )
        .await;
        assert_eq!(r.0, StatusCode::NO_CONTENT);
        assert_eq!(
            st.notifier.link(None).as_deref(),
            Some("https://hq.example.org/#/inbox")
        );

        let (s, v) = call(&st, &ada, "GET", "/api/system/notify", "").await;
        assert_eq!(s, StatusCode::OK);
        let text = v.to_string();
        assert!(!text.contains("secret_token") && !text.contains("pw-1234567"), "{text}");
        assert_eq!(
            (v["telegram"]["set"].as_bool(), v["telegram"]["file"].as_bool()),
            (Some(true), Some(false))
        );
        assert_eq!(v["smtp"]["port"], 2525);
        assert_eq!(v["smtp"]["password"], true);
        assert_eq!(v["smtp"]["updated_by"], "ada", "a name, not an id");
        assert_eq!(v["public_url"]["url"], "https://hq.example.org");

        let c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        let sealed: Vec<u8> = c
            .query_row("SELECT secret FROM notify_settings WHERE part='telegram'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(
            !sealed.windows(10).any(|w| w == &TOKEN.as_bytes()[..10]),
            "encrypted at rest"
        );
        let stored = load(&c, &Vault::open(&key_path(&st.cfg)).unwrap()).unwrap();
        assert_eq!(stored.telegram_token.as_deref(), Some(TOKEN));
        assert_eq!(stored.smtp.unwrap().password.as_deref(), Some("pw-1234567"), "kept");

        let audit = audit_rows(&st);
        let targets: Vec<&str> = audit.iter().map(|(_, t, _)| t.as_str()).collect();
        assert_eq!(targets, ["telegram", "smtp", "smtp", "public_url"]);
        assert!(
            audit
                .iter()
                .all(|(_, _, d)| !d.contains("secret_token") && !d.contains("pw-1234567"))
        );
        assert!(audit[2].2.contains(r#""password":"kept""#), "{}", audit[2].2);

        // A restarted front has them too.
        let again = FrontState::new(st.cfg.clone(), crate::front::open_instance(&st.cfg).unwrap()).unwrap();
        assert_eq!(again.notifier.available(), ["push", "webhook", "telegram", "email"]);

        let r = call(&st, &ada, "DELETE", "/api/system/notify/telegram", "").await;
        assert_eq!(r.0, StatusCode::NO_CONTENT);
        assert!(!st.notifier.available().contains(&"telegram"));
        assert_eq!(audit_rows(&st).last().unwrap().0, "notify.remove");
        // A removed transport is no failure the worker should retry.
        let c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        let ada_id: String = c
            .query_row("SELECT id FROM users WHERE username='ada'", [], |r| r.get(0))
            .unwrap();
        c.execute(
            "INSERT INTO user_channels(user_id, kind, config) VALUES(?1, 'telegram', '{\"kind\":\"telegram\",\"chat_id\":\"42\"}')",
            [&ada_id],
        )
        .unwrap();
        let m = crate::notify::Message {
            company: "lab".into(),
            kind: "question".into(),
            text: "hi".into(),
            task_id: None,
            link: None,
            ref_id: None,
            choices: None,
        };
        assert_eq!(crate::notify::deliver(&st, &ada_id, &m).await, (false, false));
    }

    #[tokio::test]
    async fn the_config_file_wins_and_is_read_only_here() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path(), "");
        let token_file = dir.path().join("telegram.token");
        std::fs::write(&token_file, format!("{TOKEN}\n")).unwrap();
        c.notify.telegram_bot_token_file = Some(token_file);
        c.notify.public_url = Some("https://file.example.org".into());
        let st = front(c).await;
        let ada = login(&st, "ada").await;
        let r = call(
            &st,
            &ada,
            "PUT",
            "/api/system/notify/telegram",
            &json!({ "token": TOKEN }).to_string(),
        )
        .await;
        assert_eq!(r.0, StatusCode::CONFLICT);
        assert_eq!(
            call(&st, &ada, "DELETE", "/api/system/notify/public_url", "").await.0,
            StatusCode::CONFLICT
        );
        let (_, v) = call(&st, &ada, "GET", "/api/system/notify", "").await;
        assert_eq!(v["telegram"]["file"], true);
        assert_eq!(v["public_url"]["url"], "https://file.example.org");
        assert_eq!(v["smtp"]["set"], false);
        assert!(audit_rows(&st).is_empty());
    }

    #[tokio::test]
    async fn a_damaged_row_never_stops_the_front() {
        let dir = tempfile::tempdir().unwrap();
        let st = front(cfg(dir.path(), "")).await;
        let c = open(&st.cfg.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        c.execute(
            "INSERT INTO notify_settings(part, config, nonce, secret, updated_ms, updated_by) VALUES('telegram', '{}', x'00', x'00', 0, 'x')",
            [],
        )
        .unwrap();
        let again = Arc::new(FrontState::new(st.cfg.clone(), crate::front::open_instance(&st.cfg).unwrap()).unwrap());
        assert!(!again.notifier.available().contains(&"telegram"));
        let ada = login(&again, "ada").await;
        let (_, v) = call(&again, &ada, "GET", "/api/system/notify", "").await;
        assert_eq!(v["telegram"]["set"], false, "shown as not set, as the notifier sees it");
    }

    #[test]
    fn urls_and_tokens_are_checked() {
        assert_eq!(
            check_url(" https://hq.example.org/ ").unwrap(),
            "https://hq.example.org"
        );
        for bad in ["hq.example.org", "ftp://x.org", "https://x.org/?a=1"] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
        assert!(check_token(TOKEN).is_ok());
        for bad in [
            "123",
            "abc:AAEsecret_token_value_xyz",
            "1:short",
            "1:has spaces in the token here",
        ] {
            assert!(check_token(bad).is_err(), "{bad}");
        }
    }
}
