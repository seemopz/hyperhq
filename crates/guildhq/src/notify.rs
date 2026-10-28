//! Notification channels (spec §12): each person picks outgoing webhook, Telegram and/or e-mail.
//! Workers hand over inbox messages through the front's internal socket; the front knows each
//! person's channels and sends. Channel secrets of the instance (bot token, SMTP password) live in
//! files readable by the front's user only, never in the shared config.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use hmac::{KeyInit, Mac};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::front::{FrontState, Peer, csrf_ok, current_user, error, speaks_for};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotifyConfig {
    /// Base URL of the UI for links in messages, e.g. `https://guildhq.example.ts.net`.
    pub public_url: Option<String>,
    /// File holding the Telegram bot token.
    pub telegram_bot_token_file: Option<PathBuf>,
    pub smtp: Option<SmtpConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmtpConfig {
    pub host: String,
    #[serde(default = "default_smtp_port")]
    pub port: u16,
    pub username: Option<String>,
    pub password_file: Option<PathBuf>,
    pub from: String,
}

fn default_smtp_port() -> u16 {
    587
}

/// A person's channel, stored as JSON per (person, kind).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Channel {
    Webhook { url: String, secret: String },
    Telegram { chat_id: String },
    Email { address: String },
}

impl Channel {
    fn kind(&self) -> &'static str {
        match self {
            Channel::Webhook { .. } => "webhook",
            Channel::Telegram { .. } => "telegram",
            Channel::Email { .. } => "email",
        }
    }

    fn validate(&self) -> anyhow::Result<()> {
        match self {
            Channel::Webhook { url, secret } => {
                check_webhook_url(url)?;
                anyhow::ensure!(secret.len() >= 16, "the webhook secret needs at least 16 characters");
            }
            Channel::Telegram { chat_id } => anyhow::ensure!(
                !chat_id.is_empty() && chat_id.len() <= 64 && chat_id.chars().all(|c| c.is_ascii_digit() || c == '-'),
                "a Telegram chat id is a number"
            ),
            Channel::Email { address } => {
                address.parse::<lettre::Address>().context("not an e-mail address")?;
            }
        }
        Ok(())
    }
}

/// Webhooks go to the public internet only: https, a host name, not this machine.
// shortcut: a host name that resolves to a private address still passes; resolve and check the
// address when people outside the admin circle get accounts.
fn check_webhook_url(url: &str) -> anyhow::Result<()> {
    if cfg!(test) && url.starts_with("http://127.0.0.1:") {
        return Ok(());
    }
    let u = reqwest::Url::parse(url).context("not a URL")?;
    if u.scheme() != "https" {
        bail!("webhooks must use https");
    }
    let host = u.host_str().unwrap_or("");
    let ip_literal = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok();
    if host.is_empty() || ip_literal || host == "localhost" || host.ends_with(".localhost") {
        bail!("webhooks need a public host name");
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub company: String,
    pub kind: String,
    pub text: String,
    pub task_id: Option<String>,
    pub link: Option<String>,
}

pub struct Notifier {
    http: reqwest::Client,
    telegram_token: Option<String>,
    telegram_api: String,
    smtp: Option<(
        lettre::AsyncSmtpTransport<lettre::Tokio1Executor>,
        lettre::message::Mailbox,
    )>,
    public_url: Option<String>,
}

fn read_secret(path: &std::path::Path) -> anyhow::Result<String> {
    Ok(std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?
        .trim()
        .to_owned())
}

impl Notifier {
    pub fn new(cfg: &NotifyConfig) -> anyhow::Result<Self> {
        let smtp = match &cfg.smtp {
            Some(s) => {
                let mut b = lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::starttls_relay(&s.host)?
                    .port(s.port)
                    .timeout(Some(Duration::from_secs(20)));
                if let (Some(user), Some(pw)) = (&s.username, &s.password_file) {
                    b = b.credentials(lettre::transport::smtp::authentication::Credentials::new(
                        user.clone(),
                        read_secret(pw)?,
                    ));
                }
                Some((b.build(), s.from.parse().context("smtp.from is not a mailbox")?))
            }
            None => None,
        };
        Ok(Notifier {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            telegram_token: cfg.telegram_bot_token_file.as_deref().map(read_secret).transpose()?,
            telegram_api: "https://api.telegram.org".into(),
            smtp,
            public_url: cfg.public_url.clone().map(|u| u.trim_end_matches('/').to_owned()),
        })
    }

    /// Channels this instance can serve.
    pub fn available(&self) -> Vec<&'static str> {
        let mut v = vec!["webhook"];
        if self.telegram_token.is_some() {
            v.push("telegram");
        }
        if self.smtp.is_some() {
            v.push("email");
        }
        v
    }

    pub fn link(&self, company: &str, task: Option<&str>) -> Option<String> {
        let base = self.public_url.as_deref()?;
        Some(match task {
            Some(t) => format!("{base}/#/c/{company}/tasks/{t}"),
            None => format!("{base}/#/c/{company}/inbox"),
        })
    }

    pub async fn send(&self, ch: &Channel, m: &Message) -> anyhow::Result<()> {
        let text = match &m.link {
            Some(l) => format!("[{}] {}\n{l}", m.company, m.text),
            None => format!("[{}] {}", m.company, m.text),
        };
        match ch {
            Channel::Webhook { url, secret } => {
                check_webhook_url(url)?;
                let body = serde_json::to_vec(m)?;
                let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes())?;
                mac.update(&body);
                let sig = format!("sha256={}", hex(&mac.finalize().into_bytes()));
                let r = self
                    .http
                    .post(url)
                    .header("content-type", "application/json")
                    .header("x-guildhq-signature", sig)
                    .body(body)
                    .send()
                    .await
                    // The URL carries the bot token (and webhook URLs may carry secrets).
                    .map_err(|e| e.without_url())?;
                anyhow::ensure!(r.status().is_success(), "webhook answered {}", r.status());
            }
            Channel::Telegram { chat_id } => {
                let token = self
                    .telegram_token
                    .as_deref()
                    .context("Telegram is not set up on this instance")?;
                let r = self
                    .http
                    .post(format!("{}/bot{token}/sendMessage", self.telegram_api))
                    .json(&json!({"chat_id": chat_id, "text": text, "disable_web_page_preview": true}))
                    .send()
                    .await
                    // The URL carries the bot token (and webhook URLs may carry secrets).
                    .map_err(|e| e.without_url())?;
                anyhow::ensure!(r.status().is_success(), "Telegram answered {}", r.status());
            }
            Channel::Email { address } => {
                use lettre::AsyncTransport;
                let (smtp, from) = self.smtp.as_ref().context("e-mail is not set up on this instance")?;
                let subject: String = format!("[{}] {}", m.company, m.text).chars().take(120).collect();
                let mail = lettre::Message::builder()
                    .from(from.clone())
                    .to(address.parse()?)
                    .subject(subject)
                    .body(text)?;
                smtp.send(mail).await?;
            }
        }
        Ok(())
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---- routes -------------------------------------------------------------------------------------

type S = State<Arc<FrontState>>;

pub fn routes() -> Router<Arc<FrontState>> {
    Router::new()
        .route("/api/me/channels", get(list_channels))
        .route("/api/me/channels/{kind}", put(put_channel).delete(delete_channel))
        .route("/api/me/channels/{kind}/test", post(test_channel))
}

pub fn internal_routes() -> Router<Arc<FrontState>> {
    Router::new().route("/internal/companies/{slug}/notify", post(notify))
}

fn channels_of(c: &rusqlite::Connection, user: &str) -> anyhow::Result<Vec<(Channel, bool)>> {
    let mut q = c.prepare("SELECT config, enabled FROM user_channels WHERE user_id=?1 ORDER BY kind")?;
    let rows: Vec<(String, bool)> = q
        .query_map([user], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(cfg, on)| serde_json::from_str(&cfg).ok().map(|ch| (ch, on)))
        .collect())
}

async fn list_channels(State(st): S, headers: HeaderMap) -> Response {
    let Some(u) = current_user(&st, &headers).await else {
        return error(StatusCode::UNAUTHORIZED, "log in first");
    };
    let res = st.db.call(move |c| channels_of(c, &u.id)).await;
    match res {
        Ok(list) => {
            let channels: Vec<serde_json::Value> = list
                .into_iter()
                .map(|(ch, on)| {
                    let mut v = serde_json::to_value(&ch).unwrap_or_default();
                    // The webhook secret is write-only.
                    if let Some(o) = v.as_object_mut() {
                        o.remove("secret");
                    }
                    v["enabled"] = json!(on);
                    v
                })
                .collect();
            Json(json!({"available": st.notifier.available(), "channels": channels})).into_response()
        }
        Err(e) => {
            tracing::error!("channels: {e:#}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelBody {
    channel: Channel,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

async fn put_channel(
    State(st): S,
    headers: HeaderMap,
    Path(kind): Path<String>,
    Json(b): Json<ChannelBody>,
) -> Response {
    if !csrf_ok(&Method::PUT, &headers) {
        return error(StatusCode::FORBIDDEN, "cross-site or non-JSON write refused");
    }
    let Some(u) = current_user(&st, &headers).await else {
        return error(StatusCode::UNAUTHORIZED, "log in first");
    };
    if b.channel.kind() != kind {
        return error(StatusCode::BAD_REQUEST, "the channel does not match the path");
    }
    if !st.notifier.available().contains(&b.channel.kind()) {
        return error(StatusCode::BAD_REQUEST, "this channel is not set up on this instance");
    }
    if let Err(e) = b.channel.validate() {
        return error(StatusCode::BAD_REQUEST, &format!("{e:#}"));
    }
    let cfg = serde_json::to_string(&b.channel).unwrap_or_default();
    let res = st
        .db
        .call(move |c| {
            c.execute(
                "INSERT INTO user_channels(user_id, kind, config, enabled) VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(user_id, kind) DO UPDATE SET config=excluded.config, enabled=excluded.enabled",
                params![u.id, kind, cfg, b.enabled],
            )?;
            Ok(())
        })
        .await;
    match res {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => {
            tracing::error!("channel: {e:#}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

async fn delete_channel(State(st): S, headers: HeaderMap, Path(kind): Path<String>) -> Response {
    if !csrf_ok(&Method::DELETE, &headers) {
        return error(StatusCode::FORBIDDEN, "cross-site or non-JSON write refused");
    }
    let Some(u) = current_user(&st, &headers).await else {
        return error(StatusCode::UNAUTHORIZED, "log in first");
    };
    let _ = st
        .db
        .call(move |c| {
            Ok(c.execute(
                "DELETE FROM user_channels WHERE user_id=?1 AND kind=?2",
                params![u.id, kind],
            )?)
        })
        .await;
    StatusCode::NO_CONTENT.into_response()
}

async fn test_channel(State(st): S, headers: HeaderMap, Path(kind): Path<String>) -> Response {
    if !csrf_ok(&Method::POST, &headers) {
        return error(StatusCode::FORBIDDEN, "cross-site or non-JSON write refused");
    }
    let Some(u) = current_user(&st, &headers).await else {
        return error(StatusCode::UNAUTHORIZED, "log in first");
    };
    let list = st.db.call(move |c| channels_of(c, &u.id)).await.unwrap_or_default();
    let Some((ch, _)) = list.into_iter().find(|(ch, _)| ch.kind() == kind) else {
        return error(StatusCode::NOT_FOUND, "no such channel");
    };
    let m = Message {
        company: "guildhq".into(),
        kind: "test".into(),
        text: "Test message: this channel works.".into(),
        task_id: None,
        link: st.notifier.public_url.clone(),
    };
    match st.notifier.send(&ch, &m).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => error(StatusCode::BAD_GATEWAY, &format!("sending failed: {e:#}")),
    }
}

#[derive(Deserialize)]
struct Outgoing {
    user_id: String,
    kind: String,
    task_id: Option<String>,
    message: String,
}

#[derive(Deserialize)]
struct Batch {
    items: Vec<Outgoing>,
}

/// A worker's batch. Accepted at once; sending runs in the background, and a channel that fails
/// is logged (the inbox item stays, so nothing is lost).
async fn notify(
    State(st): S,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<Peer>,
    Path(slug): Path<String>,
    Json(b): Json<Batch>,
) -> Response {
    if !speaks_for(peer, &slug) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Answered after sending, so the worker keeps (and retries) a batch a channel did not take;
    // a retry may repeat a message on a channel that did work, which beats losing it.
    let mut failed = false;
    for o in b.items {
        let uid = o.user_id.clone();
        let channels = st.db.call(move |c| channels_of(c, &uid)).await.unwrap_or_default();
        let m = Message {
            link: st.notifier.link(&slug, o.task_id.as_deref()),
            company: slug.clone(),
            kind: o.kind,
            text: o.message,
            task_id: o.task_id,
        };
        for (ch, _) in channels.iter().filter(|(_, on)| *on) {
            if let Err(e) = st.notifier.send(ch, &m).await {
                tracing::warn!(user = %o.user_id, channel = ch.kind(), "notification failed: {e:#}");
                failed = true;
            }
        }
    }
    if failed {
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    } else {
        StatusCode::ACCEPTED.into_response()
    }
}

#[cfg(test)]
pub(crate) fn notifier_for_tests(telegram_api: String) -> Notifier {
    Notifier {
        http: reqwest::Client::new(),
        telegram_token: Some("TOKEN".into()),
        telegram_api,
        smtp: None,
        public_url: Some("https://hq.example.org".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_are_validated() {
        let ok = Channel::Webhook {
            url: "https://hooks.example.org/x".into(),
            secret: "0123456789abcdef".into(),
        };
        assert!(ok.validate().is_ok());
        for url in [
            "http://hooks.example.org/x",
            "https://127.0.0.1/x",
            "https://localhost/x",
            "https://[::1]/x",
        ] {
            let ch = Channel::Webhook {
                url: url.into(),
                secret: "0123456789abcdef".into(),
            };
            assert!(ch.validate().is_err(), "{url}");
        }
        assert!(
            Channel::Telegram {
                chat_id: "-1001".into()
            }
            .validate()
            .is_ok()
        );
        assert!(Channel::Telegram { chat_id: "@me".into() }.validate().is_err());
        assert!(Channel::Email { address: "nope".into() }.validate().is_err());
    }

    #[tokio::test]
    async fn webhook_is_signed_and_telegram_gets_the_text() {
        use std::sync::Mutex;
        let seen: Arc<Mutex<Vec<(String, HeaderMap, String)>>> = Arc::default();
        let s2 = seen.clone();
        let app = Router::new().fallback(move |uri: axum::http::Uri, headers: HeaderMap, body: String| {
            let s = s2.clone();
            async move {
                s.lock().unwrap().push((uri.path().to_owned(), headers, body));
                StatusCode::OK
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let n = notifier_for_tests(format!("http://{addr}"));
        let m = Message {
            company: "lab".into(),
            kind: "question".into(),
            text: "heimdall asks: which disk?".into(),
            task_id: Some("t1".into()),
            link: n.link("lab", Some("t1")),
        };
        let secret = "0123456789abcdef";
        n.send(
            &Channel::Webhook {
                url: format!("http://{addr}/hook"),
                secret: secret.into(),
            },
            &m,
        )
        .await
        .unwrap();
        n.send(&Channel::Telegram { chat_id: "42".into() }, &m).await.unwrap();
        let seen = seen.lock().unwrap();
        let (path, headers, body) = &seen[0];
        assert_eq!(path, "/hook");
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body.as_bytes());
        assert_eq!(
            headers["x-guildhq-signature"],
            format!("sha256={}", hex(&mac.finalize().into_bytes()))
        );
        let (path, _, body) = &seen[1];
        assert_eq!(path, "/botTOKEN/sendMessage");
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(v["chat_id"], "42");
        assert_eq!(
            v["text"],
            "[lab] heimdall asks: which disk?\nhttps://hq.example.org/#/c/lab/tasks/t1"
        );
    }
}
