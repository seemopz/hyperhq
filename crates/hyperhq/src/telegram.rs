//! Two-way Telegram: linking a person's chat with a one-time deep link, and turning replies to
//! notifications into task comments (design: docs/telegram-chat.md).

use std::{collections::HashMap, sync::Arc, sync::Mutex, time::Duration};

use anyhow::Context;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use base64ct::Encoding;
use rusqlite::{OptionalExtension, params};
use serde_json::json;

use crate::auth::User;
use crate::front::{Caller, FrontState, csrf_ok, current_user, error, identity_headers, worker};

const CODE_TTL_MS: i64 = 10 * 60_000;

/// Pending link codes (memory only: a restart just means asking for a new link) and the bot's
/// username, cached per token.
#[derive(Default)]
pub struct Links {
    /// code -> (user id, expires at in ms)
    codes: Mutex<HashMap<String, (String, i64)>>,
    /// (token, username)
    bot: Mutex<Option<(String, String)>>,
}

pub fn routes() -> Router<Arc<FrontState>> {
    Router::new().route("/api/me/channels/telegram/link", post(start_link))
}

/// The bot's username; asks `getMe` again when the token changed.
async fn bot_username(st: &FrontState) -> Option<String> {
    let (api, token) = st.notifier.telegram()?;
    if let Some((t, name)) = st.telegram.bot.lock().unwrap().as_ref()
        && *t == token
    {
        return Some(name.clone());
    }
    let res = async {
        let c = reqwest::Client::builder().timeout(Duration::from_secs(15)).build()?;
        let v: serde_json::Value = c
            .get(format!("{api}/bot{token}/getMe"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        v["result"]["username"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("getMe: no username"))
    }
    .await;
    match res {
        Ok(name) => {
            *st.telegram.bot.lock().unwrap() = Some((token, name.clone()));
            Some(name)
        }
        Err(e) => {
            // The URL holds the token: log the cause without it.
            let e = match e.downcast::<reqwest::Error>() {
                Ok(e) => e.without_url().to_string(),
                Err(e) => format!("{e:#}"),
            };
            tracing::warn!("telegram getMe failed: {e}");
            None
        }
    }
}

async fn start_link(State(st): State<Arc<FrontState>>, headers: HeaderMap) -> Response {
    if !csrf_ok(&Method::POST, &headers) {
        return error(StatusCode::FORBIDDEN, "cross-site or non-JSON write refused");
    }
    let Some(u) = current_user(&st, &headers).await else {
        return error(StatusCode::UNAUTHORIZED, "log in first");
    };
    if st.notifier.telegram().is_none() {
        return error(StatusCode::BAD_REQUEST, "Telegram is not set up on this instance");
    }
    let Some(bot) = bot_username(&st).await else {
        return error(StatusCode::BAD_GATEWAY, "could not reach Telegram");
    };
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    let code = base64ct::Base64UrlUnpadded::encode_string(&bytes);
    let now = crate::db::now_ms();
    let mut codes = st.telegram.codes.lock().unwrap();
    codes.retain(|_, (id, exp)| *exp > now && *id != u.id);
    codes.insert(code.clone(), (u.id, now + CODE_TTL_MS));
    Json(json!({ "url": format!("https://t.me/{bot}?start={code}") })).into_response()
}

/// Why a `/start <code>` did not link the chat.
#[derive(Debug, PartialEq)]
pub(crate) enum LinkError {
    /// Unknown, used or expired.
    Unknown,
    /// The person may not sign in (disabled, missing in the directory or deleted).
    Refused,
    /// The database failed.
    Internal,
}

/// Consumes `code` and links `chat_id` to the person who asked for it; returns their username.
/// A refused link keeps the code, so it still works once the cause is fixed.
pub(crate) async fn link(st: &FrontState, code: &str, chat_id: i64) -> Result<String, LinkError> {
    let taken = st.telegram.codes.lock().unwrap().remove(code);
    let Some((user_id, exp)) = taken else {
        return Err(LinkError::Unknown);
    };
    if exp <= crate::db::now_ms() {
        return Err(LinkError::Unknown);
    }
    let chat = chat_id.to_string();
    let cfg = json!({"kind": "telegram", "chat_id": chat, "verified": true}).to_string();
    let uid = user_id.clone();
    let res = st
        .db
        .call(move |c| {
            let user_id = uid;
            let tx = c.transaction()?;
            // A code outlives the session sweep of a disabling: check the person again.
            let Some(username) = tx
                .query_row(
                    "SELECT username FROM users WHERE id=?1 AND disabled=0 AND directory_missing=0",
                    [&user_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            else {
                return Ok(None);
            };
            // One chat belongs to one person: the last link wins.
            let displaced = tx
                .prepare(
                    "SELECT user_id FROM user_channels WHERE kind='telegram' AND user_id<>?1
                     AND json_extract(config, '$.chat_id')=?2",
                )?
                .query_map(params![user_id, chat], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for other in displaced {
                unlink(&tx, &other, &format!("human:{user_id}"))?;
            }
            tx.execute(
                "INSERT INTO user_channels(user_id, kind, config, enabled) VALUES(?1, 'telegram', ?2, 1)
                 ON CONFLICT(user_id, kind) DO UPDATE SET config=excluded.config, enabled=1",
                params![user_id, cfg],
            )?;
            tx.execute(
                "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'telegram.link', ?3, '{}')",
                params![crate::db::now_ms(), format!("human:{user_id}"), user_id],
            )?;
            tx.commit()?;
            Ok(Some(username))
        })
        .await;
    let err = match res {
        Ok(Some(name)) => return Ok(name),
        Ok(None) => LinkError::Refused,
        Err(e) => {
            tracing::error!("telegram link: {e:#}");
            LinkError::Internal
        }
    };
    let mut codes = st.telegram.codes.lock().unwrap();
    // Unless the person asked for a newer code meanwhile.
    if !codes.values().any(|(id, _)| *id == user_id) {
        codes.insert(code.to_owned(), (user_id, exp));
    }
    Err(err)
}

/// Removes a person's Telegram link and audits it; the caller owns the transaction.
pub(crate) fn unlink(c: &rusqlite::Connection, user_id: &str, actor: &str) -> rusqlite::Result<usize> {
    let n = c.execute(
        "DELETE FROM user_channels WHERE kind='telegram' AND user_id=?1",
        [user_id],
    )?;
    if n > 0 {
        c.execute(
            "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'telegram.unlink', ?3, '{}')",
            params![crate::db::now_ms(), actor, user_id],
        )?;
    }
    Ok(n)
}

/// Drops a person's pending link codes (their sessions were just revoked).
pub(crate) fn forget_codes(st: &FrontState, user_id: &str) {
    st.telegram.codes.lock().unwrap().retain(|_, (id, _)| id != user_id);
}

#[cfg(not(test))]
const WORKER_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(test)]
const WORKER_TIMEOUT: Duration = Duration::from_millis(300);
const NOT_LINKED: &str = "This chat is not linked. Connect Telegram under Notifications in HyperHQ.";
const EXPIRED: &str = "This link has expired. Open HyperHQ and connect again.";
const REFUSED: &str = "Your HyperHQ account is switched off, so this chat can't be linked.";
const TRY_LATER: &str = "Something went wrong in HyperHQ. Try again later.";
const NOT_POSTED: &str = "Could not post the comment. Try again later.";
const SLOW: &str =
    "HyperHQ did not answer in time. The comment may still appear on the task; check there before you send it again.";
/// Notification kinds that ask for a decision; a comment does not make it.
const DECISIONS: &[&str] = &["approval", "plan", "mail", "delivery_review", "agent_change", "gate"];

/// The reply text for one Telegram update to bot `bot` (the token's id part), or `None` to stay
/// silent (spec: "Receiving", 1-8).
pub(crate) async fn handle(st: &FrontState, bot: &str, update: &serde_json::Value) -> Option<String> {
    let m = &update["message"];
    let chat = m["chat"]["id"].as_i64()?;
    if m["chat"]["type"] != "private" || m["from"]["id"].as_i64() != Some(chat) {
        return None;
    }
    let text = m["text"].as_str().or(m["caption"].as_str()).unwrap_or("");
    #[cfg(test)]
    assert!(text != "panic-test", "test-only panic");
    if text
        .split_whitespace()
        .next()
        .is_some_and(|c| c.split('@').next() == Some("/start"))
    {
        let code = text.split_whitespace().nth(1).unwrap_or("");
        return Some(match link(st, code, chat).await {
            Ok(name) => format!("Linked to {name}. Reply to a notification to comment on its task."),
            Err(LinkError::Unknown) => EXPIRED.into(),
            Err(LinkError::Refused) => REFUSED.into(),
            Err(LinkError::Internal) => TRY_LATER.into(),
        });
    }
    let chat_s = chat.to_string();
    let (user, directory_id) = match linked_person(st, &chat_s).await {
        Ok(Some(u)) => u,
        Ok(None) => return Some(NOT_LINKED.into()),
        Err(e) => {
            tracing::error!("telegram: finding the person: {e:#}");
            return Some(TRY_LATER.into());
        }
    };
    let Some(replied) = m["reply_to_message"]["message_id"].as_i64() else {
        return Some("Reply to a notification to comment on its task.".into());
    };
    let bot = bot.to_owned();
    let uid = user.id.clone();
    let sent = st
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT company, task_id, kind FROM telegram_sent
                 WHERE bot_id=?1 AND chat_id=?2 AND message_id=?3 AND user_id=?4 AND task_id IS NOT NULL",
                params![bot, chat_s, replied, uid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?)
        })
        .await;
    let (company, task, kind) = match sent {
        Ok(Some(s)) => s,
        Ok(None) => return Some("You can't reply to this message.".into()),
        Err(e) => {
            tracing::error!("telegram: looking up the replied-to message: {e:#}");
            return Some(TRY_LATER.into());
        }
    };
    if text.is_empty() {
        return Some("Only text replies are posted.".into());
    }
    let user = match recheck(st, &company, user, directory_id).await {
        Ok(u) => u,
        Err(text) => return Some(text.into()),
    };
    let ident = identity_headers(st, &Caller::User(user.clone()));
    let mut headers: Vec<(&str, &str)> = ident.iter().map(|(k, v)| (*k, v.as_str())).collect();
    headers.push(("content-type", "application/json"));
    headers.push(("x-hyperhq-via", "telegram"));
    let body = json!({ "body": text }).to_string();
    let uri = format!("/tasks/{task}/comments");
    // A worker that never answers must not freeze polling for everyone. Giving up does not stop
    // a worker that already has the request, so the person is told the comment may still appear.
    let res = tokio::time::timeout(
        WORKER_TIMEOUT,
        worker(st, &company).request(Method::POST, &uri, &headers, body.into()),
    )
    .await;
    let res = match res {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            tracing::warn!(user = %user.id, %company, %task, "telegram comment: worker unreachable: {e:#}");
            return Some(NOT_POSTED.into());
        }
        Err(_) => {
            tracing::warn!(user = %user.id, %company, %task, "telegram comment: no answer within {WORKER_TIMEOUT:?}");
            return Some(SLOW.into());
        }
    };
    match res.status {
        StatusCode::CREATED => {
            let mut out = String::from("Posted as a comment.");
            if res.json::<serde_json::Value>().is_ok_and(|v| v["answered"] == true) {
                out.push_str(" This answered the agent's open question.");
            }
            if DECISIONS.contains(&kind.as_str()) {
                out.push_str(" This did not decide it; open HyperHQ to decide");
                match st.notifier.link(Some(&task)) {
                    Some(l) => out.push_str(&format!(": {l}")),
                    None => out.push('.'),
                }
            }
            Some(out)
        }
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => Some("You can't comment on this task.".into()),
        s => {
            tracing::warn!(user = %user.id, %company, %task, status = %s, "telegram comment: worker refused");
            Some(NOT_POSTED.into())
        }
    }
}

/// The active person whose verified Telegram channel (on or off) has this chat id, with their
/// directory id when the directory vouches for them.
async fn linked_person(st: &FrontState, chat: &str) -> anyhow::Result<Option<(User, Option<String>)>> {
    let chat = chat.to_owned();
    st.db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT u.id,u.username,u.email,u.name,u.instance_admin,
                        CASE WHEN u.directory=1 THEN u.directory_id END
                 FROM user_channels ch JOIN users u ON u.id=ch.user_id
                 WHERE ch.kind='telegram' AND json_extract(ch.config,'$.chat_id')=?1
                   AND json_extract(ch.config,'$.verified')=1
                   AND u.disabled=0 AND u.directory_missing=0",
                [chat],
                |r| {
                    let u = User {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        email: r.get(2)?,
                        name: r.get(3)?,
                        instance_admin: r.get(4)?,
                    };
                    Ok((u, r.get(5)?))
                },
            )
            .optional()?)
        })
        .await
}

#[cfg(not(test))]
const LDAP_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
const LDAP_TIMEOUT: Duration = Duration::from_millis(500);
const GONE: &str = "The directory no longer lists your account, so nothing was posted.";

/// For a directory person: reads their entry again and updates the account and company role as a
/// sign-in would, so someone dropped from the company's groups cannot keep commenting from
/// Telegram. Directory trouble changes nothing (as for the presence job) and the comment goes on.
async fn recheck(
    st: &FrontState,
    company: &str,
    user: User,
    directory_id: Option<String>,
) -> Result<User, &'static str> {
    let (Some(cfg), Some(dir_id)) = (st.cfg.ldap.as_ref(), directory_id) else {
        return Ok(user);
    };
    let du = match tokio::time::timeout(LDAP_TIMEOUT, crate::ldap::lookup(cfg, &dir_id)).await {
        Ok(Ok(Some(du))) => du,
        Ok(Ok(None)) => return Err(GONE),
        Ok(Err(e)) => {
            tracing::warn!(user = %user.id, "telegram: directory check skipped: {e:#}");
            return Ok(user);
        }
        Err(_) => {
            tracing::warn!(user = %user.id, "telegram: directory check skipped: no answer within {LDAP_TIMEOUT:?}");
            return Ok(user);
        }
    };
    let (admin, role) = crate::ldap::roles(cfg, &du.groups);
    let fresh = match st.db.call(move |c| crate::auth::directory_user(c, &du, admin)).await {
        Ok(Some(u)) => u,
        Ok(None) => return Err(NOT_LINKED),
        Err(e) => {
            tracing::error!(user = %user.id, "telegram: updating the directory person: {e:#}");
            return Err(TRY_LATER);
        }
    };
    // Without group mappings the directory decides only the login and instance admin.
    if cfg.groups.is_empty() {
        return Ok(fresh);
    }
    // A role the worker did not take would let the old one act: nothing is posted then.
    let synced = tokio::time::timeout(WORKER_TIMEOUT, async {
        if member_role(st, company, &fresh.id).await.ok() == Some(role.clone()) {
            return true;
        }
        let turn = crate::front::role_sync_turn(&fresh.id);
        crate::front::push_role(st, company, &fresh, role, turn).await
    })
    .await;
    match synced {
        Ok(true) => Ok(fresh),
        Ok(false) | Err(_) => {
            tracing::warn!(user = %fresh.id, %company, "telegram: role sync did not land; nothing posted");
            Err(TRY_LATER)
        }
    }
}

/// The person's role in the company (`None`: not a member).
async fn member_role(st: &FrontState, company: &str, user: &str) -> anyhow::Result<Option<String>> {
    let r = crate::front::system_request(st, company, "ldap", Method::GET, "/members", Default::default()).await?;
    anyhow::ensure!(r.status.is_success(), "members answered {}", r.status);
    let list: Vec<serde_json::Value> = r.json()?;
    Ok(list
        .iter()
        .find(|m| m["user_id"] == user)
        .and_then(|m| m["role"].as_str().map(str::to_owned)))
}

/// A standing refusal (409 another poller or webhook, 401/404 bad token): logged once, not every round.
#[derive(Debug)]
struct Standing(String);
impl std::fmt::Display for Standing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Standing {}

fn poll_client() -> reqwest::Client {
    // Above the 25 s long-poll; the shared client's 15 s would cut it off.
    reqwest::Client::builder()
        .timeout(Duration::from_secs(35))
        .build()
        .expect("reqwest client")
}

/// Long-polls Telegram for replies and answers them, until the process ends.
pub async fn poll_loop(st: Arc<FrontState>) {
    let http = poll_client();
    let (mut pos, mut backoff, mut warned) = ((String::new(), 0i64), 5u64, false);
    let mut token = None;
    loop {
        // A new token, even for the same bot, deserves a fresh warning.
        let now = st.notifier.telegram().map(|(_, t)| t);
        if now != token {
            (token, warned) = (now, false);
        }
        let round = poll_once(&st, &http, &mut pos).await;
        match round {
            Ok(false) => tokio::time::sleep(Duration::from_secs(30)).await,
            Ok(true) => (backoff, warned) = (5, false),
            Err(e) => {
                if e.is::<Standing>() {
                    if !std::mem::replace(&mut warned, true) {
                        tracing::warn!("telegram polling: {e}");
                    }
                } else {
                    tracing::warn!("telegram polling failed: {e:#}");
                }
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(60);
            }
        }
    }
}

/// One `getUpdates` round: handles and answers each update. `Ok(false)`: no bot token.
async fn poll_once(st: &Arc<FrontState>, http: &reqwest::Client, pos: &mut (String, i64)) -> anyhow::Result<bool> {
    let Some((api, token)) = st.notifier.telegram() else {
        return Ok(false);
    };
    // Update ids are per bot: another bot's pending updates may sit below the old offset.
    let bot = crate::notify::bot_id(&token);
    if pos.0 != bot {
        *pos = (bot.to_owned(), 0);
    }
    let offset = &mut pos.1;
    // The URL carries the token: errors leave without it.
    let r = http
        .post(format!("{api}/bot{token}/getUpdates"))
        .json(&json!({"offset": *offset, "timeout": 25, "allowed_updates": ["message"]}))
        .send()
        .await
        .map_err(|e| e.without_url())?;
    match r.status() {
        StatusCode::CONFLICT => {
            return Err(Standing(
                "Telegram answered 409 Conflict: another poller or a webhook is using this bot".into(),
            )
            .into());
        }
        s @ (StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND) => {
            return Err(Standing(format!("Telegram answered {s}: the bot token is invalid or revoked")).into());
        }
        _ => {}
    }
    anyhow::ensure!(r.status().is_success(), "getUpdates answered {}", r.status());
    let v: serde_json::Value = r.json().await.map_err(|e| e.without_url())?;
    // Without this, an answer with no list would be polled again at once, forever.
    let updates = v["result"]
        .as_array()
        .context("getUpdates answered without a result list")?;
    for u in updates {
        // Advance before handling: an update that panics is skipped, not retried forever.
        // A failed reply is not retried either, since that would post the comment twice.
        if let Some(id) = u["update_id"].as_i64() {
            *offset = (*offset).max(id + 1);
        }
        let reply = {
            let (st, u, bot) = (st.clone(), u.clone(), bot.to_owned());
            tokio::spawn(async move { handle(&st, &bot, &u).await }).await
        };
        let reply = reply.unwrap_or_else(|e| {
            tracing::error!("telegram: handling an update panicked: {e}");
            None
        });
        if let Some(text) = reply {
            let m = &u["message"];
            let sent = http
                .post(format!("{api}/bot{token}/sendMessage"))
                .json(&json!({
                    "chat_id": m["chat"]["id"], "text": text,
                    "reply_parameters": {"message_id": m["message_id"]},
                    "link_preview_options": {"is_disabled": true},
                }))
                .send()
                .await;
            match sent {
                Ok(r) if r.status().is_success() => {}
                Ok(r) => tracing::warn!("telegram reply answered {}", r.status()),
                Err(e) => tracing::warn!("telegram reply failed: {}", e.without_url()),
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::front::tests::{PW, send_with, session, state_with_telegram};
    use axum::http::HeaderMap;
    use serde_json::Value;

    async fn mock_api() -> String {
        let app = Router::new().route(
            "/bot123:TOKEN/getMe",
            axum::routing::get(|| async { Json(json!({"ok": true, "result": {"username": "hq_bot"}})) }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        format!("http://{addr}")
    }

    async fn rows(st: &FrontState) -> Vec<(String, Value)> {
        st.db
            .call(|c| {
                let mut s = c.prepare("SELECT user_id, config FROM user_channels WHERE kind='telegram'")?;
                let r = s
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(r.into_iter()
                    .map(|(u, c)| (u, serde_json::from_str(&c).unwrap()))
                    .collect())
            })
            .await
            .unwrap()
    }

    async fn user_id(st: &FrontState, name: &'static str) -> String {
        st.db
            .call(move |c| Ok(c.query_row("SELECT id FROM users WHERE username=?1", [name], |r| r.get(0))?))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_link_code_links_once() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let cookie = session(&st).await;
        let ((s, v), _) = send_with(
            crate::front::public_router(st.clone()),
            "POST",
            "/api/me/channels/telegram/link",
            "",
            &[("content-type", "application/json"), ("cookie", &cookie)],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let url = v["url"].as_str().unwrap();
        let code = url.strip_prefix("https://t.me/hq_bot?start=").expect(url);
        assert_eq!(code.len(), 43);

        assert_eq!(link(&st, code, 42).await.as_deref(), Ok("ada"));
        let ada = user_id(&st, "ada").await;
        let r = rows(&st).await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, ada);
        assert_eq!(r[0].1, json!({"kind": "telegram", "chat_id": "42", "verified": true}));
        assert_eq!(link(&st, code, 42).await, Err(LinkError::Unknown), "a code works once");

        let audit = st
            .db
            .call(|c| {
                let mut s =
                    c.prepare("SELECT actor, target, detail FROM instance_audit WHERE action='telegram.link'")?;
                Ok(s.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(audit, vec![(format!("human:{ada}"), ada.clone(), "{}".to_string())]);

        st.telegram
            .codes
            .lock()
            .unwrap()
            .insert("old".into(), (ada, crate::db::now_ms() - 1));
        assert_eq!(
            link(&st, "old", 7).await,
            Err(LinkError::Unknown),
            "an expired code fails"
        );
        assert!(st.telegram.codes.lock().unwrap().is_empty(), "and is dropped");
    }

    #[tokio::test]
    async fn the_last_link_wins() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        crate::front::add_user(&st.cfg, "bob", "bob@example.org", "Bob", PW, false).unwrap();
        let (ada, bob) = (user_id(&st, "ada").await, user_id(&st, "bob").await);
        for (who, code) in [(&ada, "a"), (&bob, "b")] {
            let exp = crate::db::now_ms() + 60_000;
            st.telegram
                .codes
                .lock()
                .unwrap()
                .insert(code.into(), (who.clone(), exp));
            assert!(link(&st, code, 42).await.is_ok());
        }
        let r = rows(&st).await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, bob);
        let unlinks = st
            .db
            .call(|c| {
                let mut s =
                    c.prepare("SELECT actor, target, detail FROM instance_audit WHERE action='telegram.unlink'")?;
                Ok(s.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                })?
                .collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(unlinks, vec![(format!("human:{bob}"), ada, "{}".to_string())]);
    }

    #[tokio::test]
    async fn linking_needs_a_bot_and_a_new_code_replaces_the_old() {
        let dir = tempfile::tempdir().unwrap();
        let st = crate::front::tests::state(dir.path()).await;
        let cookie = session(&st).await;
        let h = [("content-type", "application/json"), ("cookie", cookie.as_str())];
        let path = "/api/me/channels/telegram/link";
        let ((s, v), _) = send_with(crate::front::public_router(st.clone()), "POST", path, "", &h).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");

        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let cookie = session(&st).await;
        let h = [("content-type", "application/json"), ("cookie", cookie.as_str())];
        for _ in 0..2 {
            let ((s, v), _) = send_with(crate::front::public_router(st.clone()), "POST", path, "", &h).await;
            assert_eq!(s, StatusCode::OK, "{v}");
        }
        assert_eq!(st.telegram.codes.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn linking_without_telegram_answers_502() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), "http://127.0.0.1:1".into()).await;
        let cookie = session(&st).await;
        let h = [("content-type", "application/json"), ("cookie", cookie.as_str())];
        let path = "/api/me/channels/telegram/link";
        let ((s, v), _) = send_with(crate::front::public_router(st.clone()), "POST", path, "", &h).await;
        assert_eq!(s, StatusCode::BAD_GATEWAY, "{v}");
        assert!(
            st.telegram.codes.lock().unwrap().is_empty(),
            "no code without a bot name"
        );
    }

    #[tokio::test]
    async fn a_disabled_person_cannot_finish_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let ada = user_id(&st, "ada").await;
        for col in ["disabled", "directory_missing"] {
            let exp = crate::db::now_ms() + 60_000;
            st.telegram.codes.lock().unwrap().insert("c".into(), (ada.clone(), exp));
            st.db
                .call(move |c| Ok(c.execute(&format!("UPDATE users SET {col}=1"), [])?))
                .await
                .unwrap();
            assert_eq!(link(&st, "c", 42).await, Err(LinkError::Refused), "{col}");
            assert!(
                st.telegram.codes.lock().unwrap().contains_key("c"),
                "{col}: the code is kept"
            );
            st.db
                .call(move |c| Ok(c.execute(&format!("UPDATE users SET {col}=0"), [])?))
                .await
                .unwrap();
        }
        assert!(rows(&st).await.is_empty());
        let audit: i64 = st
            .db
            .call(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM instance_audit WHERE action='telegram.link'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(audit, 0);
    }

    type Seen = Arc<Mutex<Vec<(Option<String>, Option<String>, Value)>>>;

    /// A worker that records `(user id, via, body)` of each comment and answers 201.
    fn mock_worker(st: &FrontState, answered: bool) -> Seen {
        let seen: Seen = Default::default();
        let s = seen.clone();
        let app = Router::new().route(
            "/tasks/{id}/comments",
            post(move |headers: HeaderMap, Json(b): Json<Value>| async move {
                let h = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_owned);
                s.lock().unwrap().push((h("x-hyperhq-user-id"), h("x-hyperhq-via"), b));
                (
                    StatusCode::CREATED,
                    Json(json!({"id": "c1", "task_id": "t1", "answered": answered})),
                )
            }),
        );
        std::fs::create_dir_all(&st.cfg.run_dir).unwrap();
        let l = crate::uds::bind_exclusive(&st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        seen
    }

    /// Ada is linked to chat 42; messages 10 (question), 11 (approval) and 12 (somebody else's) exist.
    async fn seed(st: &FrontState) -> String {
        let ada = user_id(st, "ada").await;
        let a = ada.clone();
        st.db
            .call(move |c| {
                c.execute(
                    "INSERT INTO user_channels(user_id, kind, config, enabled) VALUES(?1, 'telegram', ?2, 0)",
                    params![
                        a,
                        json!({"kind": "telegram", "chat_id": "42", "verified": true}).to_string()
                    ],
                )?;
                for (id, kind, uid) in [
                    (10, "question", a.as_str()),
                    (11, "approval", a.as_str()),
                    (12, "question", "other"),
                    (15, "gate", a.as_str()),
                ] {
                    c.execute(
                        "INSERT INTO telegram_sent VALUES('123', '42', ?1, 'one', 't1', ?2, ?3, 0)",
                        params![id, kind, uid],
                    )?;
                }
                // Recorded under another bot: must not be replyable.
                c.execute(
                    "INSERT INTO telegram_sent VALUES('999', '42', 16, 'one', 't1', 'question', ?1, 0)",
                    [&a],
                )?;
                c.execute(
                    "INSERT INTO telegram_sent VALUES('123', '42', 13, 'one', NULL, 'system', ?1, 0)",
                    [&a],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        ada
    }

    fn upd(chat_type: &str, from: i64, text: Option<&str>, reply: Option<i64>) -> Value {
        let mut m = json!({"message_id": 99, "chat": {"id": 42, "type": chat_type}, "from": {"id": from}});
        if let Some(t) = text {
            m["text"] = t.into();
        }
        if let Some(r) = reply {
            m["reply_to_message"] = json!({"message_id": r});
        }
        json!({"update_id": 7, "message": m})
    }

    async fn fixture(answered: bool) -> (tempfile::TempDir, Arc<FrontState>, Seen, String) {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let seen = mock_worker(&st, answered);
        let ada = seed(&st).await;
        (dir, st, seen, ada)
    }

    #[tokio::test]
    async fn a_reply_becomes_a_comment() {
        let (_d, st, seen, ada) = fixture(true).await;
        let r = handle(&st, "123", &upd("private", 42, Some("sda1"), Some(10)))
            .await
            .unwrap();
        assert_eq!(r, "Posted as a comment. This answered the agent's open question.");
        let got = seen.lock().unwrap().clone();
        assert_eq!(got, vec![(Some(ada), Some("telegram".into()), json!({"body": "sda1"}))]);

        let (_d, st, _seen, _) = fixture(false).await;
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10)))
            .await
            .unwrap();
        assert_eq!(r, "Posted as a comment.");
    }

    #[tokio::test]
    async fn a_reply_to_an_approval_says_it_decided_nothing() {
        let (_d, st, seen, _) = fixture(false).await;
        let r = handle(&st, "123", &upd("private", 42, Some("ok"), Some(11)))
            .await
            .unwrap();
        assert!(r.starts_with("Posted as a comment."), "{r}");
        assert!(r.contains("did not decide"), "{r}");
        assert_eq!(seen.lock().unwrap().len(), 1);
        let r = handle(&st, "123", &upd("private", 42, Some("ok"), Some(15)))
            .await
            .unwrap();
        assert!(r.contains("did not decide"), "{r}");
    }

    #[tokio::test]
    async fn a_photo_caption_becomes_the_comment() {
        let (_d, st, seen, _) = fixture(false).await;
        let mut u = upd("private", 42, None, Some(10));
        u["message"]["photo"] = json!([{"file_id": "x"}]);
        u["message"]["caption"] = "sda1".into();
        let r = handle(&st, "123", &u).await.unwrap();
        assert!(r.starts_with("Posted as a comment."), "{r}");
        assert_eq!(seen.lock().unwrap()[0].2, json!({"body": "sda1"}));
    }

    #[tokio::test]
    async fn a_panicking_update_is_skipped_and_polling_goes_on() {
        let api = Router::new().route(
            "/bot123:TOKEN/getUpdates",
            post(|| async {
                let mut u = upd("private", 42, Some("panic-test"), Some(10));
                u["update_id"] = 20.into();
                Json(json!({"ok": true, "result": [u]}))
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, api).await });
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        seed(&st).await;
        let mut pos = (String::new(), 0);
        assert!(poll_once(&st, &poll_client(), &mut pos).await.unwrap());
        assert_eq!(pos.1, 21, "the poisoned update is not fetched again");
    }

    #[tokio::test]
    async fn a_revoked_token_is_a_standing_error() {
        let api = Router::new().route("/bot123:TOKEN/getUpdates", post(|| async { StatusCode::UNAUTHORIZED }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, api).await });
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        let e = poll_once(&st, &poll_client(), &mut (String::new(), 0))
            .await
            .unwrap_err();
        assert!(e.is::<Standing>(), "{e:#}");
    }

    #[tokio::test]
    async fn strangers_and_old_links_get_help() {
        let (_d, st, seen, ada) = fixture(false).await;
        let not_linked = "This chat is not linked. Connect Telegram under Notifications in HyperHQ.";
        let mut stranger = upd("private", 55, Some("hi"), Some(10));
        stranger["message"]["chat"]["id"] = 55.into();
        assert_eq!(handle(&st, "123", &stranger).await.as_deref(), Some(not_linked));
        for (cfg, active) in [
            (json!({"kind": "telegram", "chat_id": "42"}), "disabled=0"),
            (
                json!({"kind": "telegram", "chat_id": "42", "verified": true}),
                "disabled=1",
            ),
            (
                json!({"kind": "telegram", "chat_id": "42", "verified": true}),
                "directory_missing=1",
            ),
        ] {
            let a = ada.clone();
            st.db
                .call(move |c| {
                    c.execute("UPDATE user_channels SET config=?1", [cfg.to_string()])?;
                    // One flag at a time.
                    c.execute("UPDATE users SET disabled=0, directory_missing=0", [])?;
                    c.execute(&format!("UPDATE users SET {active} WHERE id=?1"), [a])?;
                    Ok(())
                })
                .await
                .unwrap();
            let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
            assert_eq!(r.as_deref(), Some(not_linked), "{active}");
        }
        assert!(seen.lock().unwrap().is_empty(), "the worker saw nothing");
    }

    #[tokio::test]
    async fn a_reply_to_someone_elses_message_is_refused() {
        let (_d, st, seen, _) = fixture(false).await;
        for id in [12, 13, 14, 16] {
            let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(id))).await;
            assert_eq!(r.as_deref(), Some("You can't reply to this message."), "{id}");
        }
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn group_chats_are_ignored() {
        let (_d, st, seen, _) = fixture(false).await;
        assert_eq!(handle(&st, "123", &upd("group", 42, Some("hi"), Some(10))).await, None);
        // A private chat whose sender is somebody else is not the account's own chat either.
        assert_eq!(
            handle(&st, "123", &upd("private", 43, Some("hi"), Some(10))).await,
            None
        );
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn no_reply_and_no_text_get_help() {
        let (_d, st, seen, _) = fixture(false).await;
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), None)).await;
        assert_eq!(r.as_deref(), Some("Reply to a notification to comment on its task."));
        let r = handle(&st, "123", &upd("private", 42, None, Some(10))).await;
        assert_eq!(r.as_deref(), Some("Only text replies are posted."));
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn start_links_or_explains() {
        let (_d, st, _seen, ada) = fixture(false).await;
        let r = handle(&st, "123", &upd("private", 42, Some("/start nope"), None)).await;
        assert_eq!(r.as_deref(), Some(EXPIRED));
        let r = handle(&st, "123", &upd("private", 42, Some("/start"), None)).await;
        assert_eq!(r.as_deref(), Some(EXPIRED));
        let exp = crate::db::now_ms() + 60_000;
        st.telegram.codes.lock().unwrap().insert("good".into(), (ada, exp));
        let switch = |on: bool| {
            st.db
                .call(move |c| Ok(c.execute("UPDATE users SET disabled=?1", [!on])?))
        };
        switch(false).await.unwrap();
        let r = handle(&st, "123", &upd("private", 42, Some("/start good"), None)).await;
        assert_eq!(r.as_deref(), Some(REFUSED));
        switch(true).await.unwrap();
        let r = handle(&st, "123", &upd("private", 42, Some("/start good"), None)).await;
        assert_eq!(
            r.as_deref(),
            Some("Linked to ada. Reply to a notification to comment on its task.")
        );
    }

    #[tokio::test]
    async fn another_bot_starts_at_offset_zero() {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Default::default();
        let c = calls.clone();
        let api = Router::new().route(
            "/{bot}/getUpdates",
            post(
                move |axum::extract::Path(bot): axum::extract::Path<String>, Json(b): Json<Value>| async move {
                    c.lock().unwrap().push((bot, b));
                    let mut u = upd("group", 42, Some("x"), None);
                    u["update_id"] = 500.into();
                    Json(json!({"ok": true, "result": [u]}))
                },
            ),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, api).await });
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        let (http, mut pos) = (poll_client(), (String::new(), 0));
        poll_once(&st, &http, &mut pos).await.unwrap();
        assert_eq!(pos.1, 501);
        st.notifier.reload(&crate::notify_settings::Stored {
            telegram_token: Some("456:OTHER".into()),
            ..Default::default()
        });
        poll_once(&st, &http, &mut pos).await.unwrap();
        let calls = calls.lock().unwrap().clone();
        assert_eq!(
            (calls[1].0.as_str(), calls[1].1["offset"].as_i64()),
            ("bot456:OTHER", Some(0))
        );
    }

    #[tokio::test]
    async fn a_hung_worker_does_not_freeze_the_reply() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let app = Router::new().route(
            "/tasks/{id}/comments",
            post(|| async {
                std::future::pending::<()>().await;
            }),
        );
        std::fs::create_dir_all(&st.cfg.run_dir).unwrap();
        let l = crate::uds::bind_exclusive(&st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        seed(&st).await;
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
        assert_eq!(r.as_deref(), Some(SLOW), "the worker may still write it");
    }

    #[tokio::test]
    async fn the_worker_hears_the_person_and_refusals_are_explained() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let status = Arc::new(std::sync::atomic::AtomicU16::new(403));
        type Heard = Vec<(Option<String>, Option<String>)>;
        let heard: Arc<Mutex<Heard>> = Default::default();
        let (s, h) = (status.clone(), heard.clone());
        let app = Router::new().route(
            "/tasks/{id}/comments",
            post(move |headers: HeaderMap| async move {
                let get = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_owned);
                h.lock().unwrap().push((get("x-hyperhq-front"), get("content-type")));
                StatusCode::from_u16(s.load(std::sync::atomic::Ordering::SeqCst)).unwrap()
            }),
        );
        std::fs::create_dir_all(&st.cfg.run_dir).unwrap();
        let l = crate::uds::bind_exclusive(&st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        seed(&st).await;
        for code in [403, 404] {
            status.store(code, std::sync::atomic::Ordering::SeqCst);
            let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
            assert_eq!(r.as_deref(), Some("You can't comment on this task."), "{code}");
        }
        status.store(500, std::sync::atomic::Ordering::SeqCst);
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
        assert_eq!(r.as_deref(), Some(NOT_POSTED));
        let want = (Some(st.secret.clone()), Some("application/json".to_string()));
        assert_eq!(heard.lock().unwrap().clone(), vec![want; 3]);
    }

    #[tokio::test]
    async fn database_trouble_is_not_blamed_on_the_person() {
        let (_d, st, seen, ada) = fixture(false).await;
        st.db
            .call(|c| Ok(c.execute_batch("DROP TABLE telegram_sent")?))
            .await
            .unwrap();
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
        assert_eq!(r.as_deref(), Some(TRY_LATER));
        // A link that fails to save keeps its code for another try.
        let exp = crate::db::now_ms() + 60_000;
        st.telegram.codes.lock().unwrap().insert("c".into(), (ada, exp));
        st.db
            .call(|c| Ok(c.execute_batch("DROP TABLE user_channels")?))
            .await
            .unwrap();
        let r = handle(&st, "123", &upd("private", 42, Some("/start c"), None)).await;
        assert_eq!(r.as_deref(), Some(TRY_LATER));
        assert!(st.telegram.codes.lock().unwrap().contains_key("c"));
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
        assert_eq!(r.as_deref(), Some(TRY_LATER), "finding the person failed");
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_result_less_answer_backs_off() {
        let api = Router::new().route("/bot123:TOKEN/getUpdates", post(|| async { Json(json!({"ok": true})) }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, api).await });
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        let e = poll_once(&st, &poll_client(), &mut (String::new(), 0)).await;
        assert!(e.is_err(), "an error, so the loop sleeps");
    }

    #[tokio::test]
    async fn a_directory_person_is_checked_again_before_posting() {
        let dir = tempfile::tempdir().unwrap();
        let pw_file = dir.path().join("svc");
        std::fs::write(&pw_file, "svc\n").unwrap();
        let url = crate::ldap::tests::fake::serve(
            ("uid=hyperhq", "svc"),
            vec![crate::ldap::tests::fake::Person {
                dn: "uid=ada,ou=people",
                id: "id-ada",
                uid: "ada",
                mail: "ada@example.org",
                name: "Ada",
                password: "pw",
                groups: &["cn=staff"],
            }],
        )
        .await;
        let mut st = state_with_telegram(dir.path(), mock_api().await).await;
        Arc::get_mut(&mut st).unwrap().cfg.ldap = Some(crate::ldap::LdapConfig {
            url,
            starttls: false,
            bind_dn: "uid=hyperhq".into(),
            bind_password_file: pw_file,
            base_dn: "ou=people".into(),
            mail_attribute: "mail".into(),
            name_attribute: "displayName".into(),
            uid_attribute: "uid".into(),
            id_attribute: "entryUUID".into(),
            admin_group: None,
            groups: vec![crate::ldap::GroupRole {
                group: "cn=staff".into(),
                role: "member".into(),
            }],
        });
        // The worker still has Ada as an admin; the directory says member now.
        let log: Arc<Mutex<Vec<String>>> = Default::default();
        let (l1, l2) = (log.clone(), log.clone());
        let ada = seed(&st).await;
        let (a, role) = (ada.clone(), Arc::new(Mutex::new("admin")));
        let (r2, refuse) = (role.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let no = refuse.clone();
        let app = Router::new()
            .route(
                "/members",
                axum::routing::get(move || async move {
                    let r = *r2.lock().unwrap();
                    Json(json!([{"user_id": a, "role": r}]))
                }),
            )
            .route(
                "/members/{id}/sync",
                axum::routing::put(move |b: String| async move {
                    if no.load(std::sync::atomic::Ordering::SeqCst) {
                        return StatusCode::INTERNAL_SERVER_ERROR;
                    }
                    l1.lock().unwrap().push(format!("sync {b}"));
                    StatusCode::NO_CONTENT
                }),
            )
            .route(
                "/tasks/{id}/comments",
                post(move || async move {
                    l2.lock().unwrap().push("comment".into());
                    (StatusCode::CREATED, Json(json!({"answered": false})))
                }),
            );
        std::fs::create_dir_all(&st.cfg.run_dir).unwrap();
        let l = crate::uds::bind_exclusive(&st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        let set_id = |id: &'static str| {
            st.db
                .call(move |c| Ok(c.execute("UPDATE users SET directory=1, directory_id=?1", [id])?))
        };
        set_id("id-ada").await.unwrap();
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
        assert_eq!(r.as_deref(), Some("Posted as a comment."));
        let got = log.lock().unwrap().clone();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].starts_with("sync ") && got[0].contains("\"member\""), "{got:?}");
        assert_eq!(got[1], "comment", "the role is pushed first");

        // The worker has the role now: no second push.
        *role.lock().unwrap() = "member";
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
        assert_eq!(r.as_deref(), Some("Posted as a comment."));
        assert_eq!(log.lock().unwrap().clone()[2..], ["comment".to_string()]);
        log.lock().unwrap().truncate(2);

        // A push the worker refuses posts nothing: the old role must not act.
        *role.lock().unwrap() = "admin";
        refuse.store(true, std::sync::atomic::Ordering::SeqCst);
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
        assert_eq!(r.as_deref(), Some(TRY_LATER));
        assert_eq!(log.lock().unwrap().len(), 2);

        set_id("id-gone").await.unwrap();
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
        assert_eq!(r.as_deref(), Some(GONE));
        assert_eq!(log.lock().unwrap().len(), 2, "nothing posted");
    }

    #[tokio::test]
    async fn a_password_change_unlinks_telegram() {
        let (_d, st, _seen, ada) = fixture(false).await;
        let exp = crate::db::now_ms() + 60_000;
        st.telegram.codes.lock().unwrap().insert("c".into(), (ada.clone(), exp));
        let cookie = session(&st).await;
        let body = json!({"current": PW, "new": "another horse battery"}).to_string();
        let ((s, v), _) = send_with(
            crate::front::public_router(st.clone()),
            "POST",
            "/auth/password",
            &body,
            &[("content-type", "application/json"), ("cookie", &cookie)],
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
        assert!(rows(&st).await.is_empty());
        assert!(st.telegram.codes.lock().unwrap().is_empty(), "a pending code goes too");
        let unlinks: Vec<String> = st
            .db
            .call(|c| {
                let mut s = c.prepare("SELECT actor FROM instance_audit WHERE action='telegram.unlink'")?;
                Ok(s.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(unlinks, [format!("human:{ada}")]);

        // The Owner resetting Ada's password unlinks her too.
        seed_link(&st, &ada).await;
        crate::front::add_user(&st.cfg, "root", "root@example.org", "Root", PW, true).unwrap();
        let login = json!({"username": "root", "password": PW}).to_string();
        let (_, h) = send_with(
            crate::front::public_router(st.clone()),
            "POST",
            "/auth/login",
            &login,
            &[("content-type", "application/json")],
        )
        .await;
        let cookie = h
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body = json!({"password": "a third horse battery"}).to_string();
        let ((s, v), _) = send_with(
            crate::front::public_router(st.clone()),
            "PATCH",
            &format!("/api/users/{ada}"),
            &body,
            &[("content-type", "application/json"), ("cookie", &cookie)],
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
        assert!(rows(&st).await.is_empty(), "the reset unlinked Telegram");
    }

    async fn seed_link(st: &FrontState, user: &str) {
        let u = user.to_owned();
        st.db
            .call(move |c| {
                Ok(c.execute(
                    "INSERT INTO user_channels(user_id, kind, config, enabled) VALUES(?1, 'telegram', '{\"kind\":\"telegram\",\"chat_id\":\"42\",\"verified\":true}', 1)",
                    [u],
                )?)
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_loop_answers_through_the_mock() {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Default::default();
        let (c1, c2) = (calls.clone(), calls.clone());
        let api = Router::new()
            .route(
                "/bot123:TOKEN/getUpdates",
                post(move |Json(b): Json<Value>| async move {
                    c1.lock().unwrap().push(("getUpdates".into(), b));
                    Json(json!({"ok": true, "result": [upd("private", 42, Some("sda1"), Some(10))]}))
                }),
            )
            .route(
                "/bot123:TOKEN/sendMessage",
                post(move |Json(b): Json<Value>| async move {
                    c2.lock().unwrap().push(("sendMessage".into(), b));
                    Json(json!({"ok": true, "result": {"message_id": 5}}))
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, api).await });
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        let seen = mock_worker(&st, true);
        seed(&st).await;

        let mut pos = (String::new(), 0);
        assert!(poll_once(&st, &poll_client(), &mut pos).await.unwrap());
        assert_eq!(pos, ("123".to_string(), 8));
        assert_eq!(seen.lock().unwrap().len(), 1);
        let calls = calls.lock().unwrap().clone();
        assert_eq!(
            calls[0].1,
            json!({"offset": 0, "timeout": 25, "allowed_updates": ["message"]})
        );
        assert_eq!(calls[1].0, "sendMessage");
        assert_eq!(calls[1].1["reply_parameters"]["message_id"], 99);
        assert_eq!(calls[1].1["chat_id"], 42);
        assert!(calls[1].1["text"].as_str().unwrap().starts_with("Posted as a comment."));
    }
}
