//! Notification channels (spec §12): each person picks outgoing webhook, Telegram, e-mail and/or
//! Web Push on their devices.
//! Workers hand over inbox messages through the front's internal socket; the front knows each
//! person's channels and sends. The instance's transports (bot token, SMTP, public URL) come from
//! `hyperhq.toml`, whose secrets live in files readable by the front's user only, or else from the
//! System page (`notify_settings`, sealed in `instance.db`), which takes effect without a restart.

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
    /// Base URL of the UI for links in messages, e.g. `https://hyperhq.example.ts.net`.
    pub public_url: Option<String>,
    /// File holding the Telegram bot token.
    pub telegram_bot_token_file: Option<PathBuf>,
    pub smtp: Option<SmtpConfig>,
    /// Contact sent to Web Push services with every message (VAPID), e.g. `mailto:ops@example.org`.
    pub vapid_contact: Option<String>,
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
    Webhook {
        url: String,
        secret: String,
    },
    Telegram {
        chat_id: String,
        /// Set only by the deep-link flow, never by a request body: the person proved the chat is theirs.
        #[serde(default)]
        verified: bool,
    },
    Email {
        address: String,
    },
    /// A browser's push subscription (`PushSubscription` endpoint and keys, base64url).
    Push {
        endpoint: String,
        p256dh: String,
        auth: String,
    },
}

impl Channel {
    fn kind(&self) -> &'static str {
        match self {
            Channel::Webhook { .. } => "webhook",
            Channel::Telegram { .. } => "telegram",
            Channel::Email { .. } => "email",
            Channel::Push { .. } => "push",
        }
    }

    fn validate(&self) -> anyhow::Result<()> {
        match self {
            Channel::Webhook { url, secret } => {
                check_webhook_url(url)?;
                anyhow::ensure!(secret.len() >= 16, "the webhook secret needs at least 16 characters");
            }
            Channel::Telegram { chat_id, .. } => anyhow::ensure!(
                !chat_id.is_empty() && chat_id.len() <= 64 && chat_id.chars().all(|c| c.is_ascii_digit() || c == '-'),
                "a Telegram chat id is a number"
            ),
            Channel::Email { address } => {
                address.parse::<lettre::Address>().context("not an e-mail address")?;
            }
            Channel::Push { endpoint, p256dh, auth } => {
                check_webhook_url(endpoint).context("not a push endpoint")?;
                anyhow::ensure!(
                    b64(p256dh)?.len() == 65 && b64(auth)?.len() == 16,
                    "not a push subscription"
                );
            }
        }
        Ok(())
    }
}

/// Webhooks go to the public internet only: https and a host name. Where that name points is
/// checked when connecting ([`PublicOnly`]).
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
    /// The approval, plan or mail to decide; Telegram offers buttons for it. Not part of the
    /// signed webhook body, which stays as it was.
    #[serde(skip)]
    pub ref_id: Option<String>,
    /// The options of the question `ref_id` names, offered as buttons the same way.
    #[serde(skip)]
    pub choices: Option<crate::worker::store::Choices>,
}

fn b64(s: &str) -> anyhow::Result<Vec<u8>> {
    use base64ct::Encoding;
    base64ct::Base64UrlUnpadded::decode_vec(s.trim_end_matches('=')).map_err(|_| anyhow::anyhow!("not base64url"))
}

/// The instance's VAPID key (`data_dir/vapid.key`, raw P-256 secret, owner-only), made once.
fn vapid_key(data_dir: &std::path::Path) -> anyhow::Result<web_push_native::jwt_simple::algorithms::ES256KeyPair> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use web_push_native::jwt_simple::algorithms::ES256KeyPair;
    let path = data_dir.join("vapid.key");
    if let Ok(raw) = std::fs::read(&path) {
        return ES256KeyPair::from_bytes(&raw).map_err(|e| anyhow::anyhow!("{} is damaged: {e}", path.display()));
    }
    std::fs::create_dir_all(data_dir)?;
    let kp = ES256KeyPair::generate();
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(&kp.to_bytes())?;
    Ok(kp)
}

/// Resolves host names to public addresses only, so a webhook or push endpoint that people
/// choose can never reach this machine, the LAN or the tailnet — also not through a name that
/// points there, or that changes to point there after it was checked.
struct PublicOnly;

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| is_public(a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} has no public address").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn is_public(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            // 100.64.0.0/10 is carrier-grade NAT, which Tailscale uses.
            let cgnat = o[0] == 100 && (o[1] & 0xc0) == 64;
            !(v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_broadcast()
                || v.is_documentation()
                || cgnat
                || o[0] == 0)
        }
        IpAddr::V6(v) => {
            let first = v.segments()[0];
            let unique_local = (first & 0xfe00) == 0xfc00;
            let link_local = (first & 0xffc0) == 0xfe80;
            match v.to_ipv4_mapped() {
                Some(m) => is_public(IpAddr::V4(m)),
                None => !(v.is_loopback() || v.is_unspecified() || unique_local || link_local),
            }
        }
    }
}

pub type Smtp = (
    lettre::AsyncSmtpTransport<lettre::Tokio1Executor>,
    lettre::message::Mailbox,
);

/// What the instance sends with. Swapped as a whole when an admin changes a setting.
#[derive(Default)]
struct Transports {
    telegram_token: Option<String>,
    smtp: Option<Smtp>,
    public_url: Option<String>,
}

pub struct Notifier {
    http: reqwest::Client,
    pub(crate) telegram_api: String,
    /// The parts set in `hyperhq.toml`: they win over the System page.
    file: Transports,
    live: std::sync::RwLock<Arc<Transports>>,
    vapid: web_push_native::jwt_simple::algorithms::ES256KeyPair,
    vapid_contact: Option<String>,
}

pub(crate) fn read_secret(path: &std::path::Path) -> anyhow::Result<String> {
    Ok(std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?
        .trim()
        .to_owned())
}

/// Port 465 (SMTPS) expects TLS from the first byte; any other port upgrades with STARTTLS.
fn implicit_tls(port: u16) -> bool {
    port == 465
}

/// A TLS relay (implicit on port 465, STARTTLS otherwise); `login` is (username, password).
pub(crate) fn smtp_transport(
    host: &str,
    port: u16,
    login: Option<(String, String)>,
    from: &str,
) -> anyhow::Result<Smtp> {
    type T = lettre::AsyncSmtpTransport<lettre::Tokio1Executor>;
    let b = if implicit_tls(port) {
        T::relay(host)?
    } else {
        T::starttls_relay(host)?
    };
    let mut b = b.port(port).timeout(Some(Duration::from_secs(20)));
    if let Some((user, pw)) = login {
        b = b.credentials(lettre::transport::smtp::authentication::Credentials::new(user, pw));
    }
    Ok((
        b.build(),
        from.parse()
            .context("from is not a mailbox, e.g. HyperHQ <hq@example.org>")?,
    ))
}

fn trim_url(u: &str) -> String {
    u.trim_end_matches('/').to_owned()
}

impl Notifier {
    /// Unreadable secret files are errors (the front exits 78); a stored setting that no longer
    /// builds is logged and left out, so an admin can still fix it in the UI.
    pub fn new(
        cfg: &NotifyConfig,
        data_dir: &std::path::Path,
        stored: &crate::notify_settings::Stored,
    ) -> anyhow::Result<Self> {
        let smtp = match &cfg.smtp {
            Some(s) => {
                let login = match (&s.username, &s.password_file) {
                    (Some(user), Some(pw)) => Some((user.clone(), read_secret(pw)?)),
                    _ => None,
                };
                Some(smtp_transport(&s.host, s.port, login, &s.from).context("notify.smtp")?)
            }
            None => None,
        };
        let n = Notifier {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .dns_resolver(std::sync::Arc::new(PublicOnly))
                .build()?,
            telegram_api: "https://api.telegram.org".into(),
            file: Transports {
                telegram_token: cfg.telegram_bot_token_file.as_deref().map(read_secret).transpose()?,
                smtp,
                public_url: cfg.public_url.as_deref().map(trim_url),
            },
            live: Default::default(),
            vapid: vapid_key(data_dir)?,
            vapid_contact: cfg.vapid_contact.clone(),
        };
        n.reload(stored);
        Ok(n)
    }

    /// Takes the System page's settings for every part `hyperhq.toml` leaves open.
    pub fn reload(&self, stored: &crate::notify_settings::Stored) {
        let smtp = self.file.smtp.clone().or_else(|| {
            let s = stored.smtp.as_ref()?;
            s.transport()
                .inspect_err(|e| tracing::warn!("stored SMTP settings left out: {e:#}"))
                .ok()
        });
        let t = Transports {
            telegram_token: self
                .file
                .telegram_token
                .clone()
                .or_else(|| stored.telegram_token.clone()),
            smtp,
            public_url: self
                .file
                .public_url
                .clone()
                .or_else(|| stored.public_url.as_deref().map(trim_url)),
        };
        *self.live.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(t);
    }

    fn now(&self) -> Arc<Transports> {
        self.live.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Which parts `hyperhq.toml` sets: (public_url, telegram, smtp).
    pub fn from_file(&self) -> (bool, bool, bool) {
        let f = &self.file;
        (f.public_url.is_some(), f.telegram_token.is_some(), f.smtp.is_some())
    }

    pub fn public_url(&self) -> Option<String> {
        self.now().public_url.clone()
    }

    /// The public VAPID key a browser subscribes with (`applicationServerKey`, base64url).
    pub fn push_key(&self) -> String {
        use base64ct::Encoding;
        use web_push_native::jwt_simple::algorithms::ECDSAP256PublicKeyLike;
        base64ct::Base64UrlUnpadded::encode_string(&self.vapid.public_key().public_key().to_bytes_uncompressed())
    }

    /// Channels this instance can serve.
    pub fn available(&self) -> Vec<&'static str> {
        let t = self.now();
        let mut v = vec!["push", "webhook"];
        if t.telegram_token.is_some() {
            v.push("telegram");
        }
        if t.smtp.is_some() {
            v.push("email");
        }
        v
    }

    /// The System inbox of instance admins.
    pub fn system_link(&self) -> Option<String> {
        Some(format!("{}/#/system", self.public_url()?))
    }

    pub fn link(&self, task: Option<&str>) -> Option<String> {
        let base = self.public_url()?;
        Some(match task {
            Some(t) => format!("{base}/#/tasks/{t}"),
            None => format!("{base}/#/inbox"),
        })
    }

    /// The Bot API base and the token, when Telegram is set up.
    pub fn telegram(&self) -> Option<(String, String)> {
        Some((self.telegram_api.clone(), self.now().telegram_token.clone()?))
    }

    /// Sends `m`; for Telegram, returns the bot id of the token it used and the id of the message
    /// that was sent (when the answer has one).
    pub async fn send(&self, ch: &Channel, m: &Message) -> anyhow::Result<Option<(String, i64)>> {
        let t = self.now();
        // Telegram takes at most 4096 characters; the link always fits after the text.
        let short = cut(&m.text, TELEGRAM_TEXT);
        let text = match &m.link {
            Some(l) => format!("[{}] {short}\n{l}", m.company),
            None => format!("[{}] {short}", m.company),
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
                    .header("x-hyperhq-signature", sig)
                    .body(body)
                    .send()
                    .await
                    // The URL carries the bot token (and webhook URLs may carry secrets).
                    .map_err(|e| e.without_url())?;
                anyhow::ensure!(r.status().is_success(), "webhook answered {}", r.status());
            }
            Channel::Telegram { chat_id, verified } => {
                let token = t
                    .telegram_token
                    .as_deref()
                    .context("Telegram is not set up on this instance")?;
                let mut body = json!({"chat_id": chat_id, "text": text, "link_preview_options": {"is_disabled": true}});
                // Only a verified link can press them: the press is mapped back to its person.
                if *verified && let Some(k) = crate::telegram::keyboard(m) {
                    body["reply_markup"] = k;
                }
                let r = self
                    .http
                    .post(format!("{}/bot{token}/sendMessage", self.telegram_api))
                    .json(&body)
                    .send()
                    .await
                    // The URL carries the bot token (and webhook URLs may carry secrets).
                    .map_err(|e| e.without_url())?;
                anyhow::ensure!(r.status().is_success(), "Telegram answered {}", r.status());
                let v: serde_json::Value = r.json().await.unwrap_or_default();
                return Ok(v["result"]["message_id"]
                    .as_i64()
                    .map(|id| (bot_id(token).to_owned(), id)));
            }
            Channel::Push { endpoint, p256dh, auth } => {
                use web_push_native::{Auth, WebPushBuilder, p256::PublicKey};
                let ua = PublicKey::from_sec1_bytes(&b64(p256dh)?).context("bad push key")?;
                // A push message carries about 4 KB once encrypted.
                let payload =
                    json!({"title": format!("HyperHQ · {}", m.company), "body": cut(&m.text, 1500), "url": m.link});
                let req = WebPushBuilder::new(endpoint.parse()?, ua, Auth::clone_from_slice(&b64(auth)?))
                    .with_vapid(&self.vapid, &self.vapid_contact(&t))
                    .build(serde_json::to_vec(&payload)?)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                let (parts, body) = req.into_parts();
                let mut rb = self.http.post(endpoint).body(body);
                for (k, v) in &parts.headers {
                    rb = rb.header(k.as_str(), v.as_bytes());
                }
                let r = rb.send().await.map_err(|e| e.without_url())?;
                // 404/410: the browser dropped the subscription; the person sets it up again.
                if matches!(r.status().as_u16(), 404 | 410) {
                    return Err(anyhow::Error::new(Gone));
                }
                anyhow::ensure!(r.status().is_success(), "push service answered {}", r.status());
            }
            Channel::Email { address } => {
                use lettre::AsyncTransport;
                let (smtp, from) = t.smtp.as_ref().context("e-mail is not set up on this instance")?;
                let subject: String = format!("[{}] {}", m.company, m.text).chars().take(120).collect();
                let mail = lettre::Message::builder()
                    .from(from.clone())
                    .to(address.parse()?)
                    .subject(subject)
                    .body(text)?;
                smtp.send(mail).await?;
            }
        }
        Ok(None)
    }
}

/// The bot's id: the part of a token before the `:`. Safe to store, unlike the token.
pub(crate) fn bot_id(token: &str) -> &str {
    token.split(':').next().unwrap_or(token)
}

impl Notifier {
    fn vapid_contact(&self, t: &Transports) -> String {
        self.vapid_contact
            .clone()
            .or_else(|| t.public_url.clone())
            .unwrap_or_else(|| "mailto:admin@localhost".into())
    }
}

/// The most bytes of a notification's text that a chat message shows.
pub(crate) const TELEGRAM_TEXT: usize = 3000;

/// At most `max` bytes of `s`, cut at a character boundary and marked with `…`.
pub(crate) fn cut(s: &str, max: usize) -> std::borrow::Cow<'_, str> {
    if s.len() <= max {
        return s.into();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end]).into()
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
        .route("/api/push/key", get(push_key))
}

pub fn internal_routes() -> Router<Arc<FrontState>> {
    Router::new().route("/internal/companies/{slug}/notify", post(notify))
}

/// Where a channel is stored: one row per kind, except push, where each device has its own.
fn slot(ch: &Channel) -> String {
    match ch {
        Channel::Push { endpoint, .. } => format!("push-{}", &crate::auth::sha256_hex(endpoint)[..12]),
        other => other.kind().to_owned(),
    }
}

/// A person's channels: (slot, channel, enabled).
fn channels_of(c: &rusqlite::Connection, user: &str) -> anyhow::Result<Vec<(String, Channel, bool)>> {
    let mut q = c.prepare("SELECT kind, config, enabled FROM user_channels WHERE user_id=?1 ORDER BY kind")?;
    let rows: Vec<(String, String, bool)> = q
        .query_map([user], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(slot, cfg, on)| serde_json::from_str(&cfg).ok().map(|ch| (slot, ch, on)))
        .collect())
}

async fn push_key(State(st): S, headers: HeaderMap) -> Response {
    if current_user(&st, &headers).await.is_none() {
        return error(StatusCode::UNAUTHORIZED, "log in first");
    }
    Json(json!({"key": st.notifier.push_key()})).into_response()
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
                .map(|(slot, ch, on)| {
                    let mut v = serde_json::to_value(&ch).unwrap_or_default();
                    v["id"] = json!(slot);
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
    let telegram = matches!(b.channel, Channel::Telegram { .. });
    // A Telegram body's chat id is ignored below, so it needs no checking.
    if !telegram && let Err(e) = b.channel.validate() {
        return error(StatusCode::BAD_REQUEST, &format!("{e:#}"));
    }
    let cfg = serde_json::to_string(&b.channel).unwrap_or_default();
    let kind = slot(&b.channel);
    let res = st
        .db
        .call(move |c| {
            if telegram {
                // The chat id comes from the verified deep-link flow only; here a person can
                // just switch the linked chat on or off.
                return Ok(c.execute(
                    "UPDATE user_channels SET enabled=?3 WHERE user_id=?1 AND kind=?2",
                    params![u.id, kind, b.enabled],
                )?);
            }
            c.execute(
                "INSERT INTO user_channels(user_id, kind, config, enabled) VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(user_id, kind) DO UPDATE SET config=excluded.config, enabled=excluded.enabled",
                params![u.id, kind, cfg, b.enabled],
            )?;
            Ok(1)
        })
        .await;
    match res {
        Ok(0) => error(StatusCode::NOT_FOUND, "link Telegram first"),
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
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
    let res = st
        .db
        .call(move |c| {
            if kind == "telegram" {
                // The row and its audit entry, together or not at all.
                let tx = c.transaction()?;
                crate::telegram::unlink(&tx, &u.id, &format!("human:{}", u.id))?;
                tx.commit()?;
            } else {
                c.execute(
                    "DELETE FROM user_channels WHERE user_id=?1 AND kind=?2",
                    params![u.id, kind],
                )?;
            }
            Ok(())
        })
        .await;
    match res {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => {
            tracing::error!("channel delete: {e:#}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

async fn test_channel(State(st): S, headers: HeaderMap, Path(kind): Path<String>) -> Response {
    if !csrf_ok(&Method::POST, &headers) {
        return error(StatusCode::FORBIDDEN, "cross-site or non-JSON write refused");
    }
    let Some(u) = current_user(&st, &headers).await else {
        return error(StatusCode::UNAUTHORIZED, "log in first");
    };
    let list = st.db.call(move |c| channels_of(c, &u.id)).await.unwrap_or_default();
    let Some((_, ch, _)) = list.into_iter().find(|(slot, _, _)| *slot == kind) else {
        return error(StatusCode::NOT_FOUND, "no such channel");
    };
    let m = Message {
        company: "hyperhq".into(),
        kind: "test".into(),
        text: "Test message: this channel works.".into(),
        task_id: None,
        link: st.notifier.public_url(),
        ref_id: None,
        choices: None,
    };
    match st.notifier.send(&ch, &m).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => error(StatusCode::BAD_GATEWAY, &format!("sending failed: {e:#}")),
    }
}

#[derive(Deserialize)]
struct Outgoing {
    #[serde(default)]
    id: String,
    user_id: String,
    kind: String,
    task_id: Option<String>,
    message: String,
    #[serde(default)]
    ref_id: Option<String>,
    #[serde(default)]
    choices: Option<crate::worker::store::Choices>,
}

#[derive(Deserialize)]
struct Batch {
    items: Vec<Outgoing>,
}

/// A worker's batch. Sent before the answer, which names the items that reached none of their
/// person's channels, so the worker retries only those (the inbox item stays either way).
async fn notify(
    State(st): S,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<Peer>,
    Path(slug): Path<String>,
    Json(b): Json<Batch>,
) -> Response {
    if !speaks_for(peer, &slug) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Only the company's own people: something else speaking as hq-<slug> on this socket (an
    // unsandboxed agent) cannot message other companies' people.
    let members: std::collections::HashSet<String> = match crate::front::system_request(
        &st,
        &slug,
        "notify",
        axum::http::Method::GET,
        "/members",
        Default::default(),
    )
    .await
    .and_then(|r| r.json::<Vec<serde_json::Value>>())
    {
        Ok(list) => list
            .iter()
            .filter_map(|m| m["user_id"].as_str().map(str::to_owned))
            .collect(),
        Err(e) => {
            tracing::warn!(company = %slug, "notifications held: members unknown ({e:#})");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    let b = Batch {
        items: b.items.into_iter().filter(|o| members.contains(&o.user_id)).collect(),
    };
    // Answered after sending, per item: the worker retries only items that reached none of the
    // person's channels, so one broken channel never repeats messages on the others.
    let mut retry = Vec::new();
    for o in b.items {
        let m = Message {
            link: st.notifier.link(o.task_id.as_deref()),
            ref_id: o.ref_id,
            choices: o.choices,
            company: slug.clone(),
            kind: o.kind,
            text: o.message,
            task_id: o.task_id,
        };
        let (tried, delivered) = deliver(&st, &o.user_id, &m).await;
        if tried && !delivered {
            retry.push(o.id);
        }
    }
    Json(json!({ "retry": retry })).into_response()
}

/// Sends `m` on each enabled channel of a person; returns (tried any, reached any).
pub(crate) async fn deliver(st: &FrontState, user_id: &str, m: &Message) -> (bool, bool) {
    let uid = user_id.to_owned();
    let channels = st.db.call(move |c| channels_of(c, &uid)).await.unwrap_or_default();
    let (mut tried, mut delivered) = (false, false);
    // A transport an admin removed is not a failure to retry on.
    let available = st.notifier.available();
    for (slot, ch, _) in channels
        .iter()
        .filter(|(_, ch, on)| *on && available.contains(&ch.kind()))
    {
        tried = true;
        match st.notifier.send(ch, m).await {
            Ok(sent) => {
                delivered = true;
                if let (Channel::Telegram { chat_id, .. }, Some((bot, id))) = (ch, sent) {
                    record_sent(st, bot, chat_id.clone(), id, user_id, m).await;
                }
            }
            Err(e) if e.is::<Gone>() => {
                // A dropped push subscription never comes back; switch it off for good.
                let (uid, slot) = (user_id.to_owned(), slot.clone());
                let _ = st
                    .db
                    .call(move |c| {
                        c.execute(
                            "UPDATE user_channels SET enabled=0 WHERE user_id=?1 AND kind=?2",
                            rusqlite::params![uid, slot],
                        )?;
                        Ok(())
                    })
                    .await;
                tracing::info!(user = %user_id, "push subscription gone; channel switched off");
            }
            Err(e) => tracing::warn!(user = %user_id, channel = ch.kind(), "notification failed: {e:#}"),
        }
    }
    (tried, delivered)
}

/// Remembers which Telegram message carried `m`, and drops rows older than 30 days.
pub(crate) async fn record_sent(st: &FrontState, bot: String, chat: String, id: i64, user_id: &str, m: &Message) {
    let (uid, m) = (user_id.to_owned(), m.clone());
    let now = crate::db::now_ms();
    let res = st
        .db
        .call(move |c| {
            c.execute("DELETE FROM telegram_sent WHERE sent_ms < ?1", [now - 30 * 86_400_000])?;
            c.execute(
                "INSERT OR REPLACE INTO telegram_sent(bot_id, chat_id, message_id, company, task_id, kind, user_id, sent_ms, ref_id)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![bot, chat, id, m.company, m.task_id, m.kind, uid, now, m.ref_id],
            )?;
            Ok(())
        })
        .await;
    if let Err(e) = res {
        tracing::warn!(user = %user_id, "recording the Telegram message failed: {e:#}");
    }
}

/// A push service said the subscription no longer exists (404/410).
#[derive(Debug)]
struct Gone;

impl std::fmt::Display for Gone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the push subscription is gone")
    }
}

impl std::error::Error for Gone {}

#[cfg(test)]
pub(crate) fn notifier_for_tests(telegram_api: String) -> Notifier {
    let t = Transports {
        telegram_token: Some("TOKEN".into()),
        smtp: None,
        public_url: Some("https://hq.example.org".into()),
    };
    Notifier {
        http: reqwest::Client::new(),
        telegram_api,
        file: Transports::default(),
        live: std::sync::RwLock::new(Arc::new(t)),
        vapid: web_push_native::jwt_simple::algorithms::ES256KeyPair::generate(),
        vapid_contact: Some("mailto:test@example.org".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_465_uses_implicit_tls_others_starttls() {
        assert!(implicit_tls(465));
        assert!(!implicit_tls(587));
        assert!(!implicit_tls(25));
    }

    #[test]
    fn long_texts_are_cut_to_fit_each_channel() {
        assert_eq!(cut("short", 10), "short");
        let long = "ä".repeat(2000);
        let c = cut(&long, 3001);
        assert!(
            c.len() <= 3001 + "…".len() && c.ends_with('…'),
            "cut on a character boundary"
        );
    }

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
                chat_id: "-1001".into(),
                verified: false
            }
            .validate()
            .is_ok()
        );
        assert!(
            Channel::Telegram {
                chat_id: "@me".into(),
                verified: false
            }
            .validate()
            .is_err()
        );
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
            link: n.link(Some("t1")),
            ref_id: None,
            choices: None,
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
        let none = n
            .send(
                &Channel::Telegram {
                    chat_id: "42".into(),
                    verified: true,
                },
                &m,
            )
            .await
            .unwrap();
        assert_eq!(none, None, "a bare 200 still counts as sent, with no id to record");
        let seen = seen.lock().unwrap();
        let (path, headers, body) = &seen[0];
        assert_eq!(path, "/hook");
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body.as_bytes());
        assert_eq!(
            headers["x-hyperhq-signature"],
            format!("sha256={}", hex(&mac.finalize().into_bytes()))
        );
        let (path, _, body) = &seen[1];
        assert_eq!(path, "/botTOKEN/sendMessage");
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(v["chat_id"], "42");
        assert_eq!(
            v["link_preview_options"]["is_disabled"], true,
            "the current Bot API form"
        );
        assert_eq!(
            v["text"],
            "[lab] heimdall asks: which disk?\nhttps://hq.example.org/#/tasks/t1"
        );
    }

    #[tokio::test]
    async fn the_email_channel_sends_one_short_subject_and_the_text() {
        let (url, server) = crate::worker::mail::tests::fake_smtp().await;
        let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
        let n = notifier_for_tests("http://127.0.0.1:1".into());
        // The fake server speaks plain SMTP; real instances use TLS (`smtp_transport`).
        *n.live.write().unwrap() = Arc::new(Transports {
            smtp: Some((
                lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::builder_dangerous("127.0.0.1")
                    .port(port)
                    .build(),
                "HyperHQ <hq@example.org>".parse().unwrap(),
            )),
            ..Default::default()
        });
        let m = Message {
            company: "home".into(),
            kind: "question".into(),
            text: format!("heimdall asks: Which disk? {}", "x".repeat(300)),
            task_id: Some("t1".into()),
            link: Some("https://hq.example.org".into()),
            ref_id: None,
            choices: None,
        };
        n.send(
            &Channel::Email {
                address: "ada@example.org".into(),
            },
            &m,
        )
        .await
        .unwrap();
        let seen = server.await.unwrap();
        assert!(seen.contains("RCPT TO:<ada@example.org>"), "{seen}");
        let subject = seen.lines().find(|l| l.starts_with("Subject:")).unwrap();
        assert!(subject.contains("[home] heimdall asks"), "{subject}");
        assert!(
            subject.chars().count() <= "Subject: ".len() + 120,
            "one short line: {subject}"
        );
        assert!(seen.contains("Which disk?"));
    }

    #[tokio::test]
    async fn push_messages_are_encrypted_and_signed() {
        use base64ct::Encoding;
        use web_push_native::jwt_simple::algorithms::{ECDSAP256PublicKeyLike, ES256KeyPair};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<HeaderMap>();
        let app = Router::new().fallback(move |uri: axum::http::Uri, headers: HeaderMap| {
            let tx = tx.clone();
            async move {
                if uri.path() == "/gone" {
                    return StatusCode::GONE;
                }
                let _ = tx.send(headers);
                StatusCode::CREATED
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let browser = ES256KeyPair::generate();
        let enc = |b: &[u8]| base64ct::Base64UrlUnpadded::encode_string(b);
        let ch = Channel::Push {
            endpoint: format!("http://127.0.0.1:{}/push/abc", addr.port()),
            p256dh: enc(&browser.public_key().public_key().to_bytes_uncompressed()),
            auth: enc(&[7u8; 16]),
        };
        ch.validate().unwrap();
        let n = notifier_for_tests("http://unused".into());
        assert_eq!(
            b64(&n.push_key()).unwrap().len(),
            65,
            "an uncompressed P-256 key for the browser"
        );
        let m = Message {
            company: "lab".into(),
            kind: "question".into(),
            text: "Which disk?".into(),
            task_id: None,
            link: None,
            ref_id: None,
            choices: None,
        };
        n.send(&ch, &m).await.unwrap();
        let h = rx.recv().await.unwrap();
        assert_eq!(h["content-encoding"], "aes128gcm");
        let dropped = Channel::Push {
            endpoint: format!("http://127.0.0.1:{}/gone", addr.port()),
            p256dh: enc(&browser.public_key().public_key().to_bytes_uncompressed()),
            auth: enc(&[7u8; 16]),
        };
        assert!(
            n.send(&dropped, &m).await.unwrap_err().is::<Gone>(),
            "404/410 means gone"
        );
        assert!(h["authorization"].to_str().unwrap().starts_with("vapid t="));
        let bad = Channel::Push {
            endpoint: "http://example.org/x".into(),
            p256dh: "x".into(),
            auth: "y".into(),
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn only_public_addresses_are_reached() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.5",
            "172.16.0.1",
            "100.101.102.103",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "2606:4700:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[tokio::test]
    async fn names_pointing_inside_are_refused() {
        let r = reqwest::dns::Resolve::resolve(&PublicOnly, "localhost".parse().unwrap()).await;
        assert!(r.is_err());
    }

    #[test]
    fn each_push_device_has_its_own_slot() {
        let dev = |e: &str| Channel::Push {
            endpoint: e.into(),
            p256dh: String::new(),
            auth: String::new(),
        };
        assert_ne!(
            slot(&dev("https://push.example/a")),
            slot(&dev("https://push.example/b"))
        );
        assert_eq!(
            slot(&dev("https://push.example/a")),
            slot(&dev("https://push.example/a"))
        );
        assert_eq!(
            slot(&Channel::Telegram {
                chat_id: "1".into(),
                verified: false
            }),
            "telegram"
        );
    }
}
