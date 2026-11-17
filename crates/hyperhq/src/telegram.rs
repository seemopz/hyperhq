//! Two-way Telegram: linking a person's chat with a one-time deep link.

use std::{collections::HashMap, sync::Arc, sync::Mutex, time::Duration};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use base64ct::Encoding;
use rusqlite::params;
use serde_json::json;

use crate::front::{FrontState, csrf_ok, current_user, error};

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
            let e = e.downcast::<reqwest::Error>().map(|e| e.without_url().to_string());
            tracing::warn!("telegram getMe failed: {e:?}");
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

// Called by the bot's poll loop (next task).
#[allow(dead_code)]
/// Consumes `code` and links `chat_id` to the person who asked for it; returns the bot's username.
pub(crate) async fn link(st: &FrontState, code: &str, chat_id: i64) -> Result<String, &'static str> {
    let taken = st.telegram.codes.lock().unwrap().remove(code);
    let Some((user_id, exp)) = taken else {
        return Err("unknown or used link code");
    };
    if exp <= crate::db::now_ms() {
        return Err("link code expired");
    }
    let bot = bot_username(st).await.ok_or("could not reach Telegram")?;
    let chat = chat_id.to_string();
    let cfg = json!({"kind": "telegram", "chat_id": chat, "verified": true}).to_string();
    st.db
        .call(move |c| {
            let tx = c.transaction()?;
            // A code outlives the session sweep of a disabling: check the person again.
            let active = tx
                .query_row(
                    "SELECT 1 FROM users WHERE id=?1 AND disabled=0 AND directory_missing=0",
                    [&user_id],
                    |_| Ok(()),
                )
                .is_ok();
            if !active {
                return Ok(false);
            }
            // One chat belongs to one person: the last link wins.
            tx.execute(
                "DELETE FROM user_channels WHERE kind='telegram' AND user_id<>?1
                 AND json_extract(config, '$.chat_id')=?2",
                params![user_id, chat],
            )?;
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
            Ok(true)
        })
        .await
        .map_err(|e| {
            tracing::error!("telegram link: {e:#}");
            "internal error"
        })?
        .then_some(bot)
        .ok_or("unknown or used link code")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::front::tests::{PW, send_with, session, state_with_telegram};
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

        assert_eq!(link(&st, code, 42).await.as_deref(), Ok("hq_bot"));
        let ada = user_id(&st, "ada").await;
        let r = rows(&st).await;
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, ada);
        assert_eq!(r[0].1, json!({"kind": "telegram", "chat_id": "42", "verified": true}));
        assert!(link(&st, code, 42).await.is_err(), "a code works once");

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
        assert_eq!(audit, 1);

        st.telegram
            .codes
            .lock()
            .unwrap()
            .insert("old".into(), (ada, crate::db::now_ms() - 1));
        assert!(link(&st, "old", 7).await.is_err(), "an expired code fails");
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
            send_with(crate::front::public_router(st.clone()), "POST", path, "", &h).await;
        }
        assert_eq!(st.telegram.codes.lock().unwrap().len(), 1);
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
            assert!(link(&st, "c", 42).await.is_err(), "{col}");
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
}
