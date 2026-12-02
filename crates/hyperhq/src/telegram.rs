//! Two-way Telegram: linking a person's chat with a one-time deep link, turning replies to
//! notifications and answers to open questions into task comments, deciding with buttons, and
//! chatting with an agent (`agent_chat`; design: docs/telegram-chat.md).

pub(crate) mod agent_chat;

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
use crate::notify::cut;

const CODE_TTL_MS: i64 = 10 * 60_000;

/// Pending link codes (memory only: a restart just means asking for a new link) and the bot's
/// username, cached per token.
#[derive(Default)]
pub struct Links {
    /// code -> (user id, expires at in ms)
    codes: Mutex<HashMap<String, (String, i64)>>,
    /// (token, username)
    bot: Mutex<Option<(String, String)>>,
    /// person -> when their last `/chat` ended without a chat (see `agent_chat::too_early`)
    unstarted: Mutex<HashMap<String, i64>>,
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
            // It may be another Telegram account now: the open chat with an agent stays behind.
            tx.execute("DELETE FROM telegram_chats WHERE user_id=?1", [&user_id])?;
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

/// Removes a person's Telegram link, with their open chat, and audits it; the caller owns the
/// transaction.
pub(crate) fn unlink(c: &rusqlite::Connection, user_id: &str, actor: &str) -> rusqlite::Result<usize> {
    c.execute("DELETE FROM telegram_chats WHERE user_id=?1", [user_id])?;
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
const DECISIONS: &[&str] = &[
    "approval",
    "sudo",
    "plan",
    "mail",
    "delivery_review",
    "agent_change",
    "gate",
];

const NO_QUESTION: &str = "You have no open question here. Reply to a notification to comment on its task, \
                           or start a chat with an agent: /chat.";
const UNKNOWN_COMMAND: &str = "I only know the commands /chat and /stop, so nothing was sent. \
                               To answer a question with a text like this, reply to the question itself.";
const STALE: &str =
    "That question was answered or has changed, so nothing was posted. Send your message again if it still applies.";
const ANSWERED: &str = "This question was already answered or has changed, so nothing was posted.";

/// What the bot answers: a text and, when it asks something back, the buttons under it.
#[derive(Debug)]
pub(crate) struct Reply {
    text: String,
    keyboard: Option<serde_json::Value>,
}

impl From<String> for Reply {
    fn from(text: String) -> Self {
        Self { text, keyboard: None }
    }
}

impl From<&str> for Reply {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// What a person wrote: the text, or the caption of a photo or file.
fn text_of(m: &serde_json::Value) -> &str {
    m["text"].as_str().or(m["caption"].as_str()).unwrap_or("")
}

/// The answer to one Telegram message to bot `bot` (the token's id part), or `None` to stay
/// silent (spec: "Receiving", 1-8).
pub(crate) async fn handle(st: &FrontState, bot: &str, update: &serde_json::Value) -> Option<Reply> {
    let m = &update["message"];
    let chat = m["chat"]["id"].as_i64()?;
    if m["chat"]["type"] != "private" || m["from"]["id"].as_i64() != Some(chat) {
        return None;
    }
    let text = text_of(m);
    #[cfg(test)]
    assert!(text != "panic-test", "test-only panic");
    if text
        .split_whitespace()
        .next()
        .is_some_and(|c| c.split('@').next() == Some("/start"))
    {
        let code = text.split_whitespace().nth(1).unwrap_or("");
        return Some(match link(st, code, chat).await {
            Ok(name) => format!(
                "Linked to {name}. Reply to a notification to comment on its task, \
                 or start a chat with an agent: /chat."
            )
            .into(),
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
    // Also as a reply: `/stop` must never reach an agent or become a comment.
    match command(text) {
        Some((c, name)) if c == "chat" => {
            return Some(agent_chat::start(st, bot, &chat_s, user, directory_id, name).await);
        }
        Some((c, _)) if c == "stop" => return Some(agent_chat::stop(st, bot, &chat_s, &user).await),
        _ => {}
    }
    // Telegram counts in whole seconds; without a date, nothing is answered unasked.
    let written = m["date"].as_i64().map_or(0, |s| s * 1000 + 999);
    let Some(replied) = m["reply_to_message"]["message_id"].as_i64() else {
        return free(st, bot, &chat_s, user, directory_id, text, written).await;
    };
    let (bot_s, chat_id, uid) = (bot.to_owned(), chat_s.clone(), user.id.clone());
    let sent = st
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT company, task_id, kind, ref_id FROM telegram_sent
                 WHERE bot_id=?1 AND chat_id=?2 AND message_id=?3 AND user_id=?4",
                params![bot_s, chat_id, replied, uid],
                |r| {
                    let (task, ref_id) = (r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(3)?);
                    Ok((r.get::<_, String>(0)?, task, r.get::<_, String>(2)?, ref_id))
                },
            )
            .optional()?)
        })
        .await;
    let (company, task, kind) = match sent {
        // A reply to an agent's answer is a message like any other, while its chat is open.
        Ok(Some((_, None, kind, Some(hq_chat)))) if kind == "chat" => {
            return match agent_chat::open_chat(st, bot, &chat_s, &user.id).await {
                Ok(Some(open)) if open.hq_chat == hq_chat => match unsendable(text) {
                    Some(why) => Some(why.into()),
                    None => agent_chat::say(st, &open, user, directory_id, text).await,
                },
                Ok(_) => Some(agent_chat::CLOSED.into()),
                Err(e) => {
                    tracing::error!("telegram: looking up the open chat: {e:#}");
                    Some(TRY_LATER.into())
                }
            };
        }
        Ok(Some((company, Some(task), kind, _))) => (company, task, kind),
        Ok(_) => return Some("You can't reply to this message.".into()),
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
    Some(
        comment(st, &company, &user, &task, &kind, text)
            .await
            .unwrap_or_else(|e| e)
            .into(),
    )
}

/// Posts `text` on the task as the person. `Ok`: it is posted, with what the bot says about it;
/// `Err`: why not. `kind` is the kind of the notification it answers.
async fn comment(
    st: &FrontState,
    company: &str,
    user: &User,
    task: &str,
    kind: &str,
    text: &str,
) -> Result<String, String> {
    let uri = format!("/tasks/{task}/comments");
    let res = match post_as(st, company, user, &uri, json!({ "body": text }), WORKER_TIMEOUT).await {
        Ok(Some(r)) => r,
        Ok(None) => return Err(SLOW.into()),
        Err(()) => return Err(NOT_POSTED.into()),
    };
    match res.status {
        StatusCode::CREATED => {
            let mut out = String::from("Posted as a comment.");
            if res.json::<serde_json::Value>().is_ok_and(|v| v["answered"] == true) {
                out.push_str(" This answered the agent's open question.");
            }
            if DECISIONS.contains(&kind) {
                out.push_str(" This did not decide it; open HyperHQ to decide");
                match st.notifier.link(Some(task)) {
                    Some(l) => out.push_str(&format!(": {l}")),
                    None => out.push('.'),
                }
            }
            Ok(out)
        }
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => Err("You can't comment on this task.".into()),
        s => {
            tracing::warn!(user = %user.id, %company, %task, status = %s, "telegram comment: worker refused");
            Err(NOT_POSTED.into())
        }
    }
}

/// An open question that was sent to the person in this chat.
struct Question {
    /// Names this wording of it in a button: an answered or reworded question no longer matches.
    token: String,
    task: String,
    /// The question and its task's title, cut for a message.
    line: String,
    /// When it got its latest wording, and when the last one reached this chat: a repeat within
    /// the hour is not sent, so that may have been an earlier wording.
    worded: i64,
    sent: i64,
    choices: Option<crate::worker::store::Choices>,
}

/// The company, the person as the directory knows them now, and their open questions, newest first.
struct Asked {
    company: String,
    user: User,
    open: Vec<Question>,
}

/// The bot command a message starts with, in lower case, and what follows it. A command is a word
/// like `/chat` or `/chat@bot`, but not a path like `/dev/sda1`.
fn command(text: &str) -> Option<(String, &str)> {
    let text = text.trim_start();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let name = word.split('@').next()?.strip_prefix('/')?;
    let ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then(|| (name.to_ascii_lowercase(), rest.trim()))
}

/// Why a message that comments on nothing is not passed on, if it isn't.
fn unsendable(text: &str) -> Option<&'static str> {
    if text.is_empty() {
        return Some("Only text messages are posted.");
    }
    command(text).map(|_| UNKNOWN_COMMAND)
}

/// A message that is not a reply: it goes to the agent whose chat is open, else it answers the
/// person's one open question. The bot asks which one is meant when there are several, or when the
/// latest wording never reached this chat.
/// So does it for a question that came only after the message was `written` (Telegram keeps
/// messages for a day while HyperHQ is down).
async fn free(
    st: &FrontState,
    bot: &str,
    chat: &str,
    user: User,
    directory_id: Option<String>,
    text: &str,
    written: i64,
) -> Option<Reply> {
    if let Some(why) = unsendable(text) {
        return Some(why.into());
    }
    if agent_chat::too_early(st, &user.id, written) {
        return Some(agent_chat::TOO_EARLY.into());
    }
    match agent_chat::open_chat(st, bot, chat, &user.id).await {
        Ok(Some(open)) => return agent_chat::say(st, &open, user, directory_id, text).await,
        Ok(None) => {}
        Err(e) => {
            tracing::error!("telegram: looking up the open chat: {e:#}");
            return Some(TRY_LATER.into());
        }
    }
    let a = match asked(st, bot, chat, user, directory_id).await {
        Ok(a) => a,
        Err(text) => return Some(text.into()),
    };
    Some(match a.open.as_slice() {
        [] => NO_QUESTION.into(),
        [q] if q.worded <= q.sent && q.sent <= written => answer(st, &a, q, text).await.unwrap_or_else(|e| e).into(),
        open => which(open),
    })
}

/// Posts `text` as the answer to `q` and names it: the person did not reply to it themselves.
async fn answer(st: &FrontState, a: &Asked, q: &Question, text: &str) -> Result<String, String> {
    let posted = comment(st, &a.company, &a.user, &q.task, "question", text).await?;
    Ok(format!("{posted}\n\n{}", q.line))
}

/// Starts the data of a button that picks a question; its token follows (64 bytes at most in all).
const PICK: &str = "q:";
/// Telegram shows at most eight buttons in a row.
const MAX_CHOICES: usize = 8;

/// Asks which of the open questions the message answers, with one numbered button each.
fn which(open: &[Question]) -> Reply {
    let mut text = String::from("Which question does this answer?");
    let mut row = Vec::new();
    for (i, q) in open.iter().take(MAX_CHOICES).enumerate() {
        let n = i + 1;
        text.push_str(&format!("\n\n{n}. {}", q.line));
        row.push(json!({"text": n.to_string(), "callback_data": format!("{PICK}{}", q.token)}));
    }
    if open.len() > MAX_CHOICES {
        text.push_str("\n\nFor an older one, reply to its notification.");
    }
    Reply {
        text,
        keyboard: Some(json!({"inline_keyboard": [row]})),
    }
}

/// A press on one of `which`'s buttons, on the bot's message `m`: posts the message it asked about.
/// Returns like `press`. The button only names a question; it must still be open and the person's.
async fn pick(
    st: &FrontState,
    bot: &str,
    m: &serde_json::Value,
    user: User,
    directory_id: Option<String>,
    token: &str,
) -> (String, bool) {
    // Telegram sends the message that was asked about along. Only the person's own words count.
    let said = &m["reply_to_message"];
    let text = if said["from"]["id"] == m["chat"]["id"] {
        text_of(said)
    } else {
        ""
    };
    if text.is_empty() {
        return ("Your message is no longer there. Send it again.".into(), true);
    }
    let a = match asked(st, bot, &m["chat"]["id"].to_string(), user, directory_id).await {
        Ok(a) => a,
        Err(text) => return (text.into(), false),
    };
    let Some(q) = a.open.iter().find(|q| q.token == token) else {
        return (STALE.into(), true);
    };
    match answer(st, &a, q, text).await {
        Ok(text) => (text, true),
        Err(text) => (text, false),
    }
}

/// Starts the data of a button that answers its message's question; the option's index follows.
const OPTION: &str = "o:";

/// A press on option `i` under the notification of question `token`. Returns like `press`. Only
/// the wording the message showed is answered: it must still be open and the person's.
async fn choose(
    st: &FrontState,
    bot: &str,
    chat: &str,
    user: User,
    directory_id: Option<String>,
    token: &str,
    i: usize,
) -> (String, bool) {
    let a = match asked(st, bot, chat, user, directory_id).await {
        Ok(a) => a,
        Err(text) => return (text.into(), false),
    };
    let q = a.open.iter().find(|q| q.token == token);
    let Some((q, o)) = q.and_then(|q| Some((q, q.choices.as_ref()?.options.get(i)?))) else {
        return (ANSWERED.into(), true);
    };
    let text = format!("Answer: {}", o.label);
    match answer(st, &a, q, &text).await {
        Ok(posted) => (format!("{text}\n\n{posted}"), true),
        Err(text) => (text, false),
    }
}

/// The questions sent to the person in this chat that are still open on an unfinished task. An
/// inbox alone would not do: every member sees the questions asked of others. `Err`: what the bot
/// says when they can't be read.
async fn asked(
    st: &FrontState,
    bot: &str,
    chat: &str,
    user: User,
    directory_id: Option<String>,
) -> Result<Asked, &'static str> {
    let (bot, chat, uid) = (bot.to_owned(), chat.to_owned(), user.id.clone());
    let found = async {
        let Some(company) = crate::front::the_company(&st.db).await? else {
            return Ok(None);
        };
        let slug = company.clone();
        let sent: HashMap<String, i64> = st
            .db
            .call(move |c| {
                let mut q = c.prepare(
                    "SELECT task_id, MAX(sent_ms) FROM telegram_sent
                     WHERE bot_id=?1 AND chat_id=?2 AND user_id=?3 AND company=?4 AND kind='question'
                       AND task_id IS NOT NULL GROUP BY task_id",
                )?;
                Ok(
                    q.query_map(params![bot, chat, uid, slug], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<_, _>>()?,
                )
            })
            .await?;
        anyhow::Ok(Some((company, sent)))
    };
    let (company, sent) = match found.await {
        Ok(Some(f)) => f,
        Ok(None) => return Err(NO_QUESTION),
        Err(e) => {
            tracing::error!("telegram: looking up the sent questions: {e:#}");
            return Err(TRY_LATER);
        }
    };
    if sent.is_empty() {
        let open = Vec::new();
        return Ok(Asked { company, user, open });
    }
    let user = recheck(st, &company, user, directory_id).await?;
    match tokio::time::timeout(WORKER_TIMEOUT, still_open(st, &company, &user, &sent)).await {
        Ok(Ok(open)) => Ok(Asked { company, user, open }),
        Ok(Err(e)) => {
            tracing::warn!(user = %user.id, %company, "telegram: reading the open questions: {e:#}");
            Err(TRY_LATER)
        }
        Err(_) => {
            tracing::warn!(user = %user.id, %company, "telegram: no open questions within {WORKER_TIMEOUT:?}");
            Err(TRY_LATER)
        }
    }
}

/// The open questions on the tasks in `sent` (task -> when its last question went to this chat).
async fn still_open(
    st: &FrontState,
    company: &str,
    user: &User,
    sent: &HashMap<String, i64>,
) -> anyhow::Result<Vec<Question>> {
    let inbox = get_as(st, company, user, "/inbox").await?.unwrap_or_default();
    let mut open = Vec::new();
    for i in inbox
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["kind"] == "question")
    {
        let (Some(id), Some(task), Some(message)) = (i["id"].as_str(), i["task_id"].as_str(), i["message"].as_str())
        else {
            continue;
        };
        let (Some(asked), Some(worded)) = (i["created_ms"].as_i64(), i["updated_ms"].as_i64()) else {
            continue;
        };
        // An earlier, answered question on the task says nothing about this one.
        let Some(sent) = sent.get(task).filter(|s| **s >= asked) else {
            continue;
        };
        // Finishing a task leaves its question open, but free text must not reopen finished work.
        let Some(t) = get_as(st, company, user, &format!("/tasks/{task}")).await? else {
            continue;
        };
        if t["task"]["status"] == "done" || t["task"]["status"] == "cancelled" {
            continue;
        }
        let title = t["task"]["title"].as_str().unwrap_or_default();
        open.push(Question {
            token: format!("{id}:{worded}"),
            task: task.to_owned(),
            line: format!("{} ({})", cut(message, 300), cut(title, 80)),
            worded,
            sent: *sent,
            choices: serde_json::from_value(i["choices"].clone())?,
        });
    }
    Ok(open)
}

/// GETs `uri` from the company's worker as `user`; `None` when they may not see it or it is gone.
async fn get_as(st: &FrontState, company: &str, user: &User, uri: &str) -> anyhow::Result<Option<serde_json::Value>> {
    let ident = identity_headers(st, &Caller::User(user.clone()));
    let headers: Vec<(&str, &str)> = ident.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let r = worker(st, company)
        .request(Method::GET, uri, &headers, Default::default())
        .await?;
    if matches!(r.status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) {
        return Ok(None);
    }
    anyhow::ensure!(r.status.is_success(), "{uri} answered {}", r.status);
    Ok(Some(r.json()?))
}

/// POSTs `body` to the company's worker as `user`, marked as coming from Telegram. A worker that
/// never answers must not freeze polling for everyone; giving up does not stop a worker that
/// already has the request, so `Ok(None)` (no answer in time) means "may still happen".
/// `Err`: the worker could not be reached.
async fn post_as(
    st: &FrontState,
    company: &str,
    user: &User,
    uri: &str,
    body: serde_json::Value,
    wait: Duration,
) -> Result<Option<crate::uds::Response>, ()> {
    let ident = identity_headers(st, &Caller::User(user.clone()));
    let (client, path) = (worker(st, company), uri.to_owned());
    // Its own task: dropping the request would close the connection, and the worker would stop
    // halfway (a chat that is starting could keep its slot).
    // shortcut: a worker that never answers keeps this task, give it a long timeout if that happens
    let req = tokio::spawn(async move {
        let mut headers: Vec<(&str, &str)> = ident.iter().map(|(k, v)| (*k, v.as_str())).collect();
        headers.push(("content-type", "application/json"));
        headers.push(("x-hyperhq-via", "telegram"));
        client
            .request(Method::POST, &path, &headers, body.to_string().into())
            .await
    });
    match tokio::time::timeout(wait, req)
        .await
        .map(|r| r.map_err(anyhow::Error::from).flatten())
    {
        Ok(Ok(r)) => Ok(Some(r)),
        Ok(Err(e)) => {
            tracing::warn!(user = %user.id, %company, %uri, "telegram: worker unreachable: {e:#}");
            Err(())
        }
        Err(_) => {
            tracing::warn!(user = %user.id, %company, %uri, "telegram: no answer within {wait:?}");
            Ok(None)
        }
    }
}

/// Why the worker refused, in its words.
fn error_of(res: &crate::uds::Response) -> Option<String> {
    let v = res.json::<serde_json::Value>().ok()?;
    v["error"].as_str().map(str::to_owned)
}

/// A kind of notification whose buttons decide it: its decide route (`{}` is the item's id), the
/// route body's yes/no field, the button labels and what the bot says afterwards (Inbox.tsx uses
/// the same words).
struct Buttons {
    kind: &'static str,
    route: &'static str,
    field: &'static str,
    labels: (&'static str, &'static str),
    done: (&'static str, &'static str),
}

const BUTTONS: &[Buttons] = &[
    Buttons {
        kind: "approval",
        route: "/approvals/{}/decide",
        field: "allow",
        labels: ("Allow", "Deny"),
        done: ("Allowed.", "Denied."),
    },
    Buttons {
        kind: "sudo",
        route: "/approvals/{}/decide",
        field: "allow",
        labels: ("Allow", "Deny"),
        done: ("Allowed.", "Denied."),
    },
    Buttons {
        kind: "plan",
        route: "/plans/{}/decide",
        field: "approve",
        labels: ("Approve", "Reject"),
        done: ("Approved.", "Rejected."),
    },
    Buttons {
        kind: "mail",
        route: "/mails/{}/decide",
        field: "send",
        labels: ("Send", "Discard"),
        done: ("Sent.", "Discarded."),
    },
    Buttons {
        kind: "gate",
        route: "/gate-requests/{}/decide",
        field: "approve",
        labels: ("Approve", "Deny"),
        done: ("Approved.", "Denied."),
    },
    Buttons {
        kind: "agent_change",
        route: "/proposals/{}/decide",
        field: "apply",
        labels: ("Apply", "Reject"),
        done: ("Applied.", "Rejected."),
    },
    Buttons {
        kind: "delivery_review",
        route: "/tasks/{}/release",
        field: "approve",
        labels: ("Let through", "Reject"),
        done: ("Let through.", "Rejected."),
    },
];
const CANNOT_DECIDE: &str = "You can't decide this here. Open HyperHQ to decide.";

/// Yes/no buttons for a notification about one decidable item (`BUTTONS`), or one button per option
/// of a question. A press carries only `y` or `n`, or the option's index: what it decides or
/// answers, and for whom, is looked up from the message (`telegram_sent`).
pub(crate) fn keyboard(m: &crate::notify::Message) -> Option<serde_json::Value> {
    m.ref_id.as_ref()?;
    if m.kind == "question" {
        // Only under a message that shows the whole question and what each option leads to.
        let c = m
            .choices
            .as_ref()
            .filter(|_| m.text.len() <= crate::notify::TELEGRAM_TEXT)?;
        let button = |(i, o): (usize, &crate::worker::store::Choice)| {
            let star = if i == c.recommended { "★ " } else { "" };
            json!([{"text": format!("{star}{}", o.label), "callback_data": format!("{OPTION}{i}")}])
        };
        let rows: Vec<_> = c.options.iter().enumerate().map(button).collect();
        return Some(json!({"inline_keyboard": rows}));
    }
    let b = BUTTONS.iter().find(|b| b.kind == m.kind)?;
    Some(json!({"inline_keyboard": [[
        {"text": b.labels.0, "callback_data": "y"},
        {"text": b.labels.1, "callback_data": "n"},
    ]]}))
}

/// What a button press did: the text the bot answers with, and whether the buttons go (there is
/// nothing left to press them for). `None` to stay silent. Same checks as a reply (`handle`).
pub(crate) async fn press(st: &FrontState, bot: &str, update: &serde_json::Value) -> Option<(String, bool)> {
    let q = &update["callback_query"];
    let m = &q["message"];
    let chat = m["chat"]["id"].as_i64()?;
    if m["chat"]["type"] != "private" || q["from"]["id"].as_i64() != Some(chat) {
        return None;
    }
    let data = q["data"].as_str()?;
    let (picked, agent) = (data.strip_prefix(PICK), data.strip_prefix(agent_chat::AGENT));
    let option: Option<usize> = data.strip_prefix(OPTION).and_then(|i| i.parse().ok());
    let yes = data == "y";
    if picked.is_none() && agent.is_none() && option.is_none() && !yes && data != "n" {
        return None;
    }
    let message_id = m["message_id"].as_i64()?;
    let chat_s = chat.to_string();
    let (user, directory_id) = match linked_person(st, &chat_s).await {
        Ok(Some(u)) => u,
        Ok(None) => return Some((NOT_LINKED.into(), false)),
        Err(e) => {
            tracing::error!("telegram: finding the person: {e:#}");
            return Some((TRY_LATER.into(), false));
        }
    };
    if let Some(token) = picked {
        return Some(pick(st, bot, m, user, directory_id, token).await);
    }
    if let Some(agent) = agent {
        return Some(agent_chat::start_picked(st, bot, &chat_s, user, directory_id, agent).await);
    }
    let (bot_s, chat_id, uid) = (bot.to_owned(), chat_s.clone(), user.id.clone());
    let sent = st
        .db
        .call(move |c| {
            Ok(c.query_row(
                "SELECT company, kind, ref_id FROM telegram_sent
                 WHERE bot_id=?1 AND chat_id=?2 AND message_id=?3 AND user_id=?4 AND ref_id IS NOT NULL",
                params![bot_s, chat_id, message_id, uid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()?)
        })
        .await;
    let (company, kind, ref_id) = match sent {
        Ok(Some(s)) => s,
        Ok(None) => return Some((CANNOT_DECIDE.into(), false)),
        Err(e) => {
            tracing::error!("telegram: looking up the pressed message: {e:#}");
            return Some((TRY_LATER.into(), false));
        }
    };
    if let Some(i) = option {
        // Never a decision on another kind of item.
        return Some(if kind == "question" {
            choose(st, bot, &chat_s, user, directory_id, &ref_id, i).await
        } else {
            (CANNOT_DECIDE.into(), false)
        });
    }
    let Some(b) = BUTTONS.iter().find(|b| b.kind == kind) else {
        return Some((CANNOT_DECIDE.into(), false));
    };
    let user = match recheck(st, &company, user, directory_id).await {
        Ok(u) => u,
        Err(text) => return Some((text.into(), false)),
    };
    let uri = b.route.replace("{}", &ref_id);
    // Sending a mail may take the SMTP timeout (30 s) on its own.
    let res = match post_as(st, &company, &user, &uri, json!({ b.field: yes }), 2 * WORKER_TIMEOUT).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            let text =
                "HyperHQ did not answer in time. It may still be decided; check in HyperHQ before you press again.";
            return Some((text.into(), false));
        }
        Err(()) => return Some(("Could not decide. Try again later.".into(), false)),
    };
    Some(match res.status {
        s if s.is_success() => {
            // A failed send goes back to a draft that can be sent again.
            let mail = res.json::<serde_json::Value>().unwrap_or_default();
            if b.kind == "mail" && yes && mail["status"] != "sent" {
                let why = mail["error"].as_str().unwrap_or("unknown error");
                (
                    format!("Sending failed: {why}. The draft is still open in HyperHQ."),
                    false,
                )
            } else {
                ((if yes { b.done.0 } else { b.done.1 }).into(), true)
            }
        }
        StatusCode::BAD_REQUEST | StatusCode::CONFLICT => match error_of(&res) {
            Some(e) if e.contains("already decided") => ("This was already decided.".into(), true),
            Some(e) => (format!("Not decided: {e}."), false),
            None => ("Could not decide. Try again later.".into(), false),
        },
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => ("You can't decide this.".into(), false),
        s => {
            tracing::warn!(user = %user.id, %company, %uri, status = %s, "telegram decision: worker refused");
            ("Could not decide. Try again later.".into(), false)
        }
    })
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
        // Goes on where the last process left off; a bot never polled starts at 0.
        let b = bot.to_owned();
        let stored = st
            .db
            .call(move |c| {
                Ok(
                    c.query_row("SELECT next_offset FROM telegram_poll WHERE bot_id=?1", [&b], |r| {
                        r.get(0)
                    })
                    .optional()?,
                )
            })
            .await?;
        *pos = (bot.to_owned(), stored.unwrap_or(0));
    }
    let offset = &mut pos.1;
    // The URL carries the token: errors leave without it.
    let r = http
        .post(format!("{api}/bot{token}/getUpdates"))
        .json(&json!({"offset": *offset, "timeout": 25, "allowed_updates": ["message", "callback_query"]}))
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
            save_offset(st, bot, *offset).await;
        }
        let q = &u["callback_query"];
        if let Some(id) = q["id"].as_str() {
            // Ends the button's progress bar; Telegram wants this for every press, refused or not.
            bot_call(
                http,
                &api,
                &token,
                "answerCallbackQuery",
                json!({"callback_query_id": id}),
            )
            .await;
        }
        let reply = {
            let (st, u, bot) = (st.clone(), u.clone(), bot.to_owned());
            tokio::spawn(async move {
                if u["callback_query"].is_object() {
                    press(&st, &bot, &u).await.map(|(t, done)| (Reply::from(t), done))
                } else {
                    handle(&st, &bot, &u).await.map(|r| (r, false))
                }
            })
            .await
        };
        let reply = reply.unwrap_or_else(|e| {
            tracing::error!("telegram: handling an update panicked: {e}");
            None
        });
        let Some((reply, decided)) = reply else { continue };
        // A press answers on the notification it came from, a reply on the person's message.
        let m = if q.is_object() { &q["message"] } else { &u["message"] };
        if decided {
            let markup = json!({"chat_id": m["chat"]["id"], "message_id": m["message_id"], "reply_markup": {"inline_keyboard": []}});
            bot_call(http, &api, &token, "editMessageReplyMarkup", markup).await;
        }
        let mut body = json!({
            "chat_id": m["chat"]["id"], "text": reply.text,
            "reply_parameters": {"message_id": m["message_id"]},
            "link_preview_options": {"is_disabled": true},
        });
        if let Some(k) = reply.keyboard {
            body["reply_markup"] = k;
        }
        bot_call(http, &api, &token, "sendMessage", body).await;
    }
    Ok(true)
}

/// Stores where polling goes on, before the update is handled: after a crash an update is skipped
/// rather than handled twice. A failed write is logged, polling goes on from memory.
async fn save_offset(st: &FrontState, bot: &str, offset: i64) {
    let b = bot.to_owned();
    let r = st
        .db
        .call(move |c| {
            c.execute(
                "INSERT INTO telegram_poll(bot_id, next_offset) VALUES(?1, ?2)
                 ON CONFLICT(bot_id) DO UPDATE SET next_offset=excluded.next_offset",
                params![b, offset],
            )?;
            Ok(())
        })
        .await;
    if let Err(e) = r {
        tracing::warn!("telegram: storing the poll offset failed: {e:#}");
    }
}

/// Calls a Bot API method; a failure is logged without the URL, which carries the token.
async fn bot_call(http: &reqwest::Client, api: &str, token: &str, method: &str, body: serde_json::Value) {
    match http.post(format!("{api}/bot{token}/{method}")).json(&body).send().await {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => tracing::warn!("telegram {method} answered {}", r.status()),
        Err(e) => tracing::warn!("telegram {method} failed: {}", e.without_url()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::front::tests::{PW, send_with, session, state_with_telegram};
    use axum::http::HeaderMap;
    use serde_json::Value;

    /// The text of the bot's answer; most tests check only that.
    pub(super) async fn handle(st: &FrontState, bot: &str, update: &Value) -> Option<String> {
        super::handle(st, bot, update).await.map(|r| r.text)
    }

    pub(super) async fn mock_api() -> String {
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

    pub(super) async fn user_id(st: &FrontState, name: &'static str) -> String {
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
    pub(super) async fn seed(st: &FrontState) -> String {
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
                        "INSERT INTO telegram_sent VALUES('123', '42', ?1, 'one', 't1', ?2, ?3, 0, CASE WHEN ?2='approval' THEN 'ap1' END)",
                        params![id, kind, uid],
                    )?;
                }
                // Recorded under another bot: must not be replyable.
                c.execute(
                    "INSERT INTO telegram_sent VALUES('999', '42', 16, 'one', 't1', 'question', ?1, 0, NULL)",
                    [&a],
                )?;
                c.execute(
                    "INSERT INTO telegram_sent VALUES('123', '42', 13, 'one', NULL, 'system', ?1, 0, NULL)",
                    [&a],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        ada
    }

    pub(super) fn upd(chat_type: &str, from: i64, text: Option<&str>, reply: Option<i64>) -> Value {
        let mut m = json!({"message_id": 99, "date": 1, "chat": {"id": 42, "type": chat_type}, "from": {"id": from}});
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
        assert_eq!(r.as_deref(), Some(NO_QUESTION), "the worker shows Ada no inbox");
        let r = handle(&st, "123", &upd("private", 42, None, None)).await;
        assert_eq!(r.as_deref(), Some("Only text messages are posted."));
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
            Some(
                "Linked to ada. Reply to a notification to comment on its task, \
                 or start a chat with an agent: /chat."
            )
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
    async fn a_restart_goes_on_at_the_stored_offset() {
        let offsets: Arc<Mutex<Vec<Option<i64>>>> = Default::default();
        let o = offsets.clone();
        let api = Router::new().route(
            "/bot123:TOKEN/getUpdates",
            post(move |Json(b): Json<Value>| async move {
                o.lock().unwrap().push(b["offset"].as_i64());
                let mut u = upd("group", 42, Some("x"), None);
                u["update_id"] = 500.into();
                Json(json!({"ok": true, "result": [u]}))
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, api).await });
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        let http = poll_client();
        poll_once(&st, &http, &mut (String::new(), 0)).await.unwrap();
        // A new process starts with an empty position, as poll_loop does.
        let mut pos = (String::new(), 0);
        poll_once(&st, &http, &mut pos).await.unwrap();
        assert_eq!(*offsets.lock().unwrap(), [Some(0), Some(501)]);
        assert_eq!(pos, ("123".to_string(), 501));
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
    async fn giving_up_does_not_stop_the_worker() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let (tx, mut finished) = tokio::sync::mpsc::channel(1);
        let app = Router::new().route(
            "/tasks/{id}/comments",
            post(move || async move {
                tokio::time::sleep(2 * WORKER_TIMEOUT).await;
                tx.send(()).await.unwrap();
            }),
        );
        std::fs::create_dir_all(&st.cfg.run_dir).unwrap();
        let l = crate::uds::bind_exclusive(&st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        seed(&st).await;
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), Some(10))).await;
        assert_eq!(r.as_deref(), Some(SLOW));
        let done = tokio::time::timeout(4 * WORKER_TIMEOUT, finished.recv()).await;
        assert_eq!(done, Ok(Some(())), "the worker's handler runs to its end");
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
        let r = handle(&st, "123", &upd("private", 42, Some("hi"), None)).await;
        assert_eq!(r.as_deref(), Some(GONE), "without a reply too");
        let a = ada.clone();
        st.db
            .call(move |c| {
                Ok(c.execute(
                    "INSERT INTO telegram_chats(user_id, bot_id, chat_id, company, hq_chat, agent)
                     VALUES(?1, '123', '42', 'one', 'hq1', 'nova')",
                    [a],
                )?)
            })
            .await
            .unwrap();
        for text in ["hi", "/chat nova", "/chat"] {
            let r = handle(&st, "123", &upd("private", 42, Some(text), None)).await;
            assert_eq!(r.as_deref(), Some(GONE), "{text}: nor with an agent's chat open");
        }
        assert_eq!(press(&st, "123", &pressed(60, "c:a")).await, Some((GONE.into(), false)));
        assert_eq!(log.lock().unwrap().len(), 2, "nothing posted");
    }

    /// A worker with this inbox whose task `done` is done; records `(path, user id, body)` of each
    /// comment, which resolves the task's question as the real one does.
    fn asking_worker(st: &FrontState, inbox: Value) -> (Seen, Arc<Mutex<Value>>) {
        let seen: Seen = Default::default();
        let inbox = Arc::new(Mutex::new(inbox));
        let (s, i1, i2) = (seen.clone(), inbox.clone(), inbox.clone());
        let app = Router::new()
            .route(
                "/inbox",
                axum::routing::get(move || async move {
                    let v = i1.lock().unwrap().clone();
                    let status = if v.is_array() { 200 } else { 500 };
                    (StatusCode::from_u16(status).unwrap(), Json(v))
                }),
            )
            .route(
                "/tasks/{id}",
                axum::routing::get(|axum::extract::Path(id): axum::extract::Path<String>| async move {
                    let status = if id == "done" { "done" } else { "blocked" };
                    Json(json!({"task": {"title": format!("Task {id}"), "status": status}}))
                }),
            )
            .route(
                "/tasks/{id}/comments",
                post(
                    move |axum::extract::Path(id): axum::extract::Path<String>,
                          headers: HeaderMap,
                          Json(b): Json<Value>| async move {
                        let user = headers.get("x-hyperhq-user-id").unwrap().to_str().unwrap().to_owned();
                        s.lock().unwrap().push((Some(id.clone()), Some(user), b));
                        let mut inbox = i2.lock().unwrap();
                        let open = inbox.as_array_mut().unwrap();
                        let before = open.len();
                        open.retain(|i| i["task_id"] != id.as_str());
                        (StatusCode::CREATED, Json(json!({"answered": open.len() < before})))
                    },
                ),
            );
        std::fs::create_dir_all(&st.cfg.run_dir).unwrap();
        let l = crate::uds::bind_exclusive(&st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        (seen, inbox)
    }

    /// An open question on `task`, asked at 100 and last worded at `worded`.
    pub(super) fn question(task: &str, worded: i64) -> Value {
        json!({"id": format!("q-{task}"), "kind": "question", "task_id": task,
               "message": format!("Nova asks: which disk for {task}?"), "created_ms": 100, "updated_ms": worded})
    }

    /// Ada's chat got a question on each of these tasks at 200 (message ids from 30).
    pub(super) async fn asked_in_chat(st: &FrontState, ada: &str, tasks: &'static [&'static str]) {
        let ada = ada.to_owned();
        st.db
            .call(move |c| {
                for (n, task) in tasks.iter().enumerate() {
                    c.execute(
                        "INSERT INTO telegram_sent VALUES('123', '42', ?1, 'one', ?2, 'question', ?3, 200, NULL)",
                        params![30 + n as i64, task, ada],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_message_answers_the_one_open_question_of_this_chat() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        // Not Ada's here: `t1` went to her chat before this question was asked (and to others
        // since), `new` never did. `done` is finished, and an approval is no question.
        let approval = json!({"id": "a", "kind": "approval", "task_id": "a1", "message": "rm",
                              "created_ms": 100, "updated_ms": 100});
        let (seen, _) = asking_worker(
            &st,
            json!([
                question("t1", 100),
                question("new", 100),
                question("done", 100),
                approval,
                question("a1", 150)
            ]),
        );
        let ada = seed(&st).await;
        st.db
            .call(|c| Ok(c.execute("UPDATE telegram_sent SET sent_ms=200 WHERE message_id IN (12, 16)", [])?))
            .await
            .unwrap();
        asked_in_chat(&st, &ada, &["a1", "done"]).await;
        // Written before the question came (HyperHQ was down meanwhile): not its answer.
        let mut old = upd("private", 42, Some("yes"), None);
        old["message"]["date"] = (-1).into();
        let ask = super::handle(&st, "123", &old).await.unwrap();
        assert!(
            ask.keyboard.is_some() && seen.lock().unwrap().is_empty(),
            "{}",
            ask.text
        );
        let r = handle(&st, "123", &upd("private", 42, Some("/dev/sda1"), None)).await;
        assert_eq!(
            r.as_deref(),
            Some(
                "Posted as a comment. This answered the agent's open question.\n\n\
                 Nova asks: which disk for a1? (Task a1)"
            )
        );
        let want = (Some("a1".into()), Some(ada), json!({"body": "/dev/sda1"}));
        assert_eq!(seen.lock().unwrap().clone(), vec![want]);
        // It is answered now, so the next message answers nothing.
        let r = handle(&st, "123", &upd("private", 42, Some("thanks"), None)).await;
        assert_eq!(r.as_deref(), Some(NO_QUESTION));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn commands_and_unreadable_inboxes_answer_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let (seen, inbox) = asking_worker(&st, json!([question("a1", 100)]));
        let ada = seed(&st).await;
        asked_in_chat(&st, &ada, &["a1"]).await;
        for command in ["/help", "/etc now", "/task@hq_bot"] {
            let r = handle(&st, "123", &upd("private", 42, Some(command), None)).await;
            assert_eq!(r.as_deref(), Some(UNKNOWN_COMMAND), "{command}");
        }
        *inbox.lock().unwrap() = json!({"error": "internal"});
        let r = handle(&st, "123", &upd("private", 42, Some("sda1"), None)).await;
        assert_eq!(r.as_deref(), Some(TRY_LATER), "trouble is not \"no question\"");
        assert!(seen.lock().unwrap().is_empty());
    }

    /// A press on the button `data` under the bot's question about Ada's message `said`.
    fn picked(data: &str, said: Value) -> Value {
        let mut u = pressed(50, data);
        u["callback_query"]["message"]["reply_to_message"] = said;
        u
    }

    #[tokio::test]
    async fn several_open_questions_are_picked_with_a_button() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let (seen, inbox) = asking_worker(&st, json!([question("a1", 100), question("a2", 100)]));
        let ada = seed(&st).await;
        asked_in_chat(&st, &ada, &["a1", "a2"]).await;
        let ask = super::handle(&st, "123", &upd("private", 42, Some("sda1"), None))
            .await
            .unwrap();
        assert_eq!(
            ask.text,
            "Which question does this answer?\n\n1. Nova asks: which disk for a1? (Task a1)\n\n\
             2. Nova asks: which disk for a2? (Task a2)"
        );
        assert_eq!(
            ask.keyboard.unwrap()["inline_keyboard"],
            json!([[{"text": "1", "callback_data": "q:q-a1:100"}, {"text": "2", "callback_data": "q:q-a2:100"}]])
        );
        assert!(seen.lock().unwrap().is_empty(), "nothing is posted before the press");

        // Only Ada's own message is posted: not a missing one, not the bot's words.
        let mine = json!({"message_id": 99, "from": {"id": 42}, "text": "sda1"});
        let bots = json!({"message_id": 98, "from": {"id": 123}, "text": "Allowed."});
        for said in [Value::Null, bots] {
            let r = press(&st, "123", &picked("q:q-a2:100", said)).await;
            assert_eq!(
                r,
                Some(("Your message is no longer there. Send it again.".into(), true))
            );
        }
        // Nor for a question that is not hers, or under another bot.
        let r = press(&st, "123", &picked("q:q-t1:100", mine.clone())).await;
        assert_eq!(r, Some((STALE.into(), true)));
        let r = press(&st, "999", &picked("q:q-a2:100", mine.clone())).await;
        assert_eq!(r, Some((STALE.into(), true)));
        assert!(seen.lock().unwrap().is_empty());

        let (text, done) = press(&st, "123", &picked("q:q-a2:100", mine.clone())).await.unwrap();
        assert!(text.ends_with("which disk for a2? (Task a2)") && done, "{text}");
        let want = (Some("a2".into()), Some(ada), json!({"body": "sda1"}));
        assert_eq!(seen.lock().unwrap().clone(), vec![want]);
        // A second press, and one for a question asked differently since, post nothing.
        let r = press(&st, "123", &picked("q:q-a2:100", mine.clone())).await;
        assert_eq!(r, Some((STALE.into(), true)));
        *inbox.lock().unwrap() = json!([question("a1", 300)]);
        let r = press(&st, "123", &picked("q:q-a1:100", mine)).await;
        assert_eq!(r, Some((STALE.into(), true)));
        assert_eq!(seen.lock().unwrap().len(), 1);
        // Its new wording never reached the chat, so even the only question is shown first.
        let ask = super::handle(&st, "123", &upd("private", 42, Some("sda1"), None))
            .await
            .unwrap();
        assert_eq!(
            ask.keyboard.unwrap()["inline_keyboard"],
            json!([[{"text": "1", "callback_data": "q:q-a1:300"}]])
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_long_list_of_questions_fits_telegrams_limits() {
        // As long as `still_open` makes them, with ids as `new_id` makes them.
        let q = || Question {
            token: format!("{}:{}", crate::db::new_id(), crate::db::now_ms()),
            task: "t".into(),
            line: format!("{} ({})", cut(&"x".repeat(999), 300), cut(&"y".repeat(999), 80)),
            worded: 0,
            sent: 0,
            choices: None,
        };
        let r = which(&(0..20).map(|_| q()).collect::<Vec<_>>());
        assert!(r.text.len() < 4096, "{}", r.text.len());
        assert!(r.text.ends_with("For an older one, reply to its notification."));
        let keyboard = r.keyboard.unwrap();
        let row = keyboard["inline_keyboard"][0].as_array().unwrap();
        assert_eq!(row.len(), MAX_CHOICES);
        assert!(row.iter().all(|b| b["callback_data"].as_str().unwrap().len() <= 64));
    }

    #[tokio::test]
    async fn the_loop_sends_the_choices_under_the_persons_message() {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Default::default();
        let c = calls.clone();
        let api = Router::new().route(
            "/bot123:TOKEN/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>, Json(b): Json<Value>| async move {
                    c.lock().unwrap().push((method, b));
                    Json(json!({"ok": true, "result": [upd("private", 42, Some("sda1"), None)]}))
                },
            ),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, api).await });
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        asking_worker(&st, json!([question("a1", 100), question("a2", 100)]));
        let ada = seed(&st).await;
        asked_in_chat(&st, &ada, &["a1", "a2"]).await;
        poll_once(&st, &poll_client(), &mut (String::new(), 0)).await.unwrap();
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[1].0, "sendMessage");
        // The press brings this message back with the person's words.
        assert_eq!(calls[1].1["reply_parameters"]["message_id"], 99);
        assert_eq!(calls[1].1["reply_markup"]["inline_keyboard"][0][1]["text"], "2");
    }

    /// A press of `data` on message `msg` in Ada's chat.
    pub(super) fn pressed(msg: i64, data: &str) -> Value {
        json!({"update_id": 8, "callback_query": {"id": "q1", "from": {"id": 42}, "data": data,
               "message": {"message_id": msg, "chat": {"id": 42, "type": "private"}}}})
    }

    type Answer = Arc<Mutex<(u16, Value)>>;

    /// A worker whose decide routes record `(path, user id, body)` and give `answer`.
    fn deciding_worker(st: &FrontState) -> (Seen, Answer) {
        let seen: Seen = Default::default();
        let answer: Answer = Arc::new(Mutex::new((204, Value::Null)));
        let (s, a) = (seen.clone(), answer.clone());
        let decide = post(
            move |uri: axum::http::Uri, headers: HeaderMap, Json(b): Json<Value>| async move {
                let user = headers
                    .get("x-hyperhq-user-id")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                s.lock().unwrap().push((Some(uri.path().to_owned()), user, b));
                let (code, body) = a.lock().unwrap().clone();
                (StatusCode::from_u16(code).unwrap(), Json(body))
            },
        );
        let app = Router::new()
            .route("/{route}/{id}/decide", decide.clone())
            .route("/tasks/{id}/release", decide);
        std::fs::create_dir_all(&st.cfg.run_dir).unwrap();
        let l = crate::uds::bind_exclusive(&st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        (seen, answer)
    }

    #[tokio::test]
    async fn buttons_decide_an_approval_as_the_person() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let (seen, answer) = deciding_worker(&st);
        let ada = seed(&st).await;
        let r = press(&st, "123", &pressed(11, "y")).await;
        assert_eq!(r, Some(("Allowed.".into(), true)));
        assert_eq!(
            seen.lock().unwrap().clone(),
            vec![(Some("/approvals/ap1/decide".into()), Some(ada), json!({"allow": true}))]
        );
        *answer.lock().unwrap() = (400, json!({"error": "this request was already decided"}));
        let r = press(&st, "123", &pressed(11, "n")).await;
        assert_eq!(r, Some(("This was already decided.".into(), true)), "the buttons go");
        assert_eq!(seen.lock().unwrap()[1].2, json!({"allow": false}));
        *answer.lock().unwrap() = (403, Value::Null);
        let r = press(&st, "123", &pressed(11, "y")).await;
        assert_eq!(r, Some(("You can't decide this.".into(), false)));

        // Nothing to decide on a question; nothing at all from strangers or with odd data.
        let r = press(&st, "123", &pressed(10, "y")).await;
        assert_eq!(r, Some((CANNOT_DECIDE.into(), false)));
        let r = press(&st, "999", &pressed(11, "y")).await;
        assert_eq!(r, Some((CANNOT_DECIDE.into(), false)), "another bot's message");
        assert_eq!(press(&st, "123", &pressed(11, "maybe")).await, None);
        let mut stranger = pressed(11, "y");
        stranger["callback_query"]["from"]["id"] = 43.into();
        assert_eq!(press(&st, "123", &stranger).await, None);
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    /// `question` with the options `sdb` and `sdc`.
    fn card(task: &str, worded: i64) -> Value {
        let mut q = question(task, worded);
        q["choices"] = json!({"recommended": 1, "options": [
            {"label": "sdb", "consequence": "Wipes it."}, {"label": "sdc", "consequence": null}]});
        q
    }

    #[tokio::test]
    async fn an_option_button_answers_its_question_as_the_person() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let (seen, inbox) = asking_worker(&st, json!([card("a1", 100), card("a2", 100)]));
        let ada = seed(&st).await;
        asked_in_chat(&st, &ada, &["a1", "a2"]).await;
        st.db
            .call(|c| Ok(c.execute("UPDATE telegram_sent SET ref_id='q-a1:100' WHERE message_id=30", [])?))
            .await
            .unwrap();
        // Never a yes/no, never on another item, message or bot, and no option that isn't there.
        for (bot, msg, data) in [
            ("123", 30, "y"),
            ("123", 11, "o:0"),
            ("123", 31, "o:0"),
            ("999", 30, "o:0"),
        ] {
            let r = press(&st, bot, &pressed(msg, data)).await;
            assert_eq!(r, Some((CANNOT_DECIDE.into(), false)), "{bot} {msg} {data}");
        }
        assert_eq!(press(&st, "123", &pressed(30, "o:x")).await, None);
        let r = press(&st, "123", &pressed(30, "o:2")).await;
        assert_eq!(r, Some((ANSWERED.into(), true)));
        // Asked again with other options since: the old buttons answer nothing.
        *inbox.lock().unwrap() = json!([card("a1", 150), card("a2", 100)]);
        let r = press(&st, "123", &pressed(30, "o:0")).await;
        assert_eq!(r, Some((ANSWERED.into(), true)));
        assert!(seen.lock().unwrap().is_empty());

        *inbox.lock().unwrap() = json!([card("a1", 100), card("a2", 100)]);
        let (text, done) = press(&st, "123", &pressed(30, "o:1")).await.unwrap();
        assert!(
            done && text.starts_with("Answer: sdc\n\nPosted as a comment. This answered"),
            "{text}"
        );
        let want = (Some("a1".into()), Some(ada), json!({"body": "Answer: sdc"}));
        assert_eq!(seen.lock().unwrap().clone(), vec![want]);
        let r = press(&st, "123", &pressed(30, "o:1")).await;
        assert_eq!(r, Some((ANSWERED.into(), true)), "a second press posts nothing");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_question_gets_one_button_per_option() {
        let mut m = crate::notify::Message {
            company: "one".into(),
            kind: "question".into(),
            text: "Which disk?".into(),
            task_id: Some("t1".into()),
            link: None,
            ref_id: Some("q:1".into()),
            choices: serde_json::from_value(card("t1", 1)["choices"].clone()).unwrap(),
        };
        assert_eq!(
            keyboard(&m).unwrap()["inline_keyboard"],
            json!([[{"text": "sdb", "callback_data": "o:0"}], [{"text": "★ sdc", "callback_data": "o:1"}]])
        );
        // The message would not show every option and what it leads to.
        m.text = "x".repeat(3001);
        assert!(keyboard(&m).is_none());
    }

    #[tokio::test]
    async fn a_mail_that_fails_to_send_keeps_its_buttons() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let (seen, answer) = deciding_worker(&st);
        let ada = seed(&st).await;
        st.db
            .call(move |c| {
                Ok(c.execute(
                    "INSERT INTO telegram_sent VALUES('123', '42', 17, 'one', 't1', 'mail', ?1, 0, 'm1')",
                    [ada],
                )?)
            })
            .await
            .unwrap();
        *answer.lock().unwrap() = (200, json!({"status": "draft", "error": "SMTP refused"}));
        let r = press(&st, "123", &pressed(17, "y")).await;
        assert_eq!(
            r,
            Some((
                "Sending failed: SMTP refused. The draft is still open in HyperHQ.".into(),
                false
            ))
        );
        assert_eq!(seen.lock().unwrap()[0].2, json!({"send": true}));
        *answer.lock().unwrap() = (200, json!({"status": "discarded"}));
        assert_eq!(
            press(&st, "123", &pressed(17, "n")).await,
            Some(("Discarded.".into(), true))
        );
    }

    #[tokio::test]
    async fn gates_agent_changes_and_delivery_reviews_are_decided_too() {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let (seen, answer) = deciding_worker(&st);
        let ada = seed(&st).await;
        let a = ada.clone();
        st.db
            .call(move |c| {
                for (id, kind, ref_id) in [
                    (20, "gate", "g1"),
                    (21, "agent_change", "p1"),
                    (22, "delivery_review", "t1"),
                ] {
                    c.execute(
                        "INSERT INTO telegram_sent VALUES('123', '42', ?1, 'one', 't1', ?2, ?3, 0, ?4)",
                        params![id, kind, a, ref_id],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let cases = [
            (
                20,
                "y",
                "/gate-requests/g1/decide",
                json!({"approve": true}),
                "Approved.",
            ),
            (21, "n", "/proposals/p1/decide", json!({"apply": false}), "Rejected."),
            (22, "y", "/tasks/t1/release", json!({"approve": true}), "Let through."),
        ];
        for (msg, data, path, body, said) in cases {
            assert_eq!(
                press(&st, "123", &pressed(msg, data)).await,
                Some((said.into(), true)),
                "{path}"
            );
            let last = seen.lock().unwrap().last().cloned().unwrap();
            assert_eq!(last, (Some(path.into()), Some(ada.clone()), body));
        }
        // The worker's "already decided" words for each of them take the buttons away.
        for e in [
            "this request was already decided",
            "this proposal was already decided",
            "this task was already decided or never waited for approval",
        ] {
            *answer.lock().unwrap() = (400, json!({"error": e}));
            let r = press(&st, "123", &pressed(22, "n")).await;
            assert_eq!(r, Some(("This was already decided.".into(), true)), "{e}");
        }
        // A gate that decides for itself keeps the buttons and says why.
        *answer.lock().unwrap() = (400, json!({"error": "this request is decided at the gate itself"}));
        let r = press(&st, "123", &pressed(20, "y")).await;
        assert_eq!(
            r,
            Some(("Not decided: this request is decided at the gate itself.".into(), false))
        );
        // So does a conflict (an outdated proposal): trying again later would never help.
        *answer.lock().unwrap() = (409, json!({"error": "AGENT.md changed since this was proposed"}));
        let r = press(&st, "123", &pressed(21, "y")).await;
        assert_eq!(
            r,
            Some(("Not decided: AGENT.md changed since this was proposed.".into(), false))
        );
    }

    #[test]
    fn only_decidable_items_with_an_id_get_buttons() {
        let m = |kind: &str, ref_id: Option<&str>| crate::notify::Message {
            company: "one".into(),
            kind: kind.into(),
            text: "x".into(),
            task_id: Some("t1".into()),
            link: None,
            ref_id: ref_id.map(str::to_owned),
            choices: None,
        };
        assert!(keyboard(&m("sudo", Some("a1"))).is_some() && keyboard(&m("sudo", None)).is_none());
        let k = keyboard(&m("plan", Some("p1"))).unwrap();
        assert_eq!(
            k["inline_keyboard"][0][0],
            json!({"text": "Approve", "callback_data": "y"})
        );
        assert_eq!(
            k["inline_keyboard"][0][1],
            json!({"text": "Reject", "callback_data": "n"})
        );
        assert!(keyboard(&m("mail", Some("m1"))).is_some());
        assert!(keyboard(&m("approval", None)).is_none());
        assert_eq!(
            keyboard(&m("gate", Some("g1"))).unwrap()["inline_keyboard"][0][0]["text"],
            "Approve"
        );
        assert_eq!(
            keyboard(&m("delivery_review", Some("t1"))).unwrap()["inline_keyboard"][0][0]["text"],
            "Let through"
        );
        assert!(keyboard(&m("agent_change", Some("p1"))).is_some());
        assert!(
            keyboard(&m("agent_change", None)).is_none(),
            "a widening change has no id"
        );
        assert!(keyboard(&m("question", Some("q"))).is_none());
    }

    #[tokio::test]
    async fn a_press_is_answered_then_its_buttons_go() {
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Default::default();
        let c = calls.clone();
        let api = Router::new().route(
            "/bot123:TOKEN/{method}",
            post(
                move |axum::extract::Path(method): axum::extract::Path<String>, Json(b): Json<Value>| async move {
                    c.lock().unwrap().push((method.clone(), b));
                    if method == "getUpdates" {
                        return Json(json!({"ok": true, "result": [pressed(11, "y")]}));
                    }
                    Json(json!({"ok": true, "result": true}))
                },
            ),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, api).await });
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        deciding_worker(&st);
        seed(&st).await;
        poll_once(&st, &poll_client(), &mut (String::new(), 0)).await.unwrap();
        let calls = calls.lock().unwrap().clone();
        let names: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(
            names,
            [
                "getUpdates",
                "answerCallbackQuery",
                "editMessageReplyMarkup",
                "sendMessage"
            ]
        );
        assert_eq!(calls[1].1, json!({"callback_query_id": "q1"}));
        assert_eq!(
            calls[2].1,
            json!({"chat_id": 42, "message_id": 11, "reply_markup": {"inline_keyboard": []}})
        );
        assert_eq!(calls[3].1["text"], "Allowed.");
        assert_eq!(calls[3].1["reply_parameters"]["message_id"], 11);
    }

    #[tokio::test]
    async fn only_a_verified_chat_gets_buttons() {
        let bodies: Arc<Mutex<Vec<Value>>> = Default::default();
        let b2 = bodies.clone();
        let api = Router::new().route(
            "/bot123:TOKEN/sendMessage",
            post(move |Json(b): Json<Value>| async move {
                b2.lock().unwrap().push(b);
                Json(json!({"ok": true, "result": {"message_id": 5}}))
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, api).await });
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        let m = crate::notify::Message {
            company: "one".into(),
            kind: "approval".into(),
            text: "wants rm".into(),
            task_id: Some("t1".into()),
            link: None,
            ref_id: Some("ap1".into()),
            choices: None,
        };
        for verified in [true, false] {
            let ch = crate::notify::Channel::Telegram {
                chat_id: "42".into(),
                verified,
            };
            let sent = st.notifier.send(&ch, &m).await.unwrap();
            assert_eq!(sent, Some(("123".to_string(), 5)));
        }
        let b = bodies.lock().unwrap().clone();
        assert_eq!(b[0]["reply_markup"]["inline_keyboard"][0][0]["text"], "Allow");
        assert!(
            b[1].get("reply_markup").is_none(),
            "an unverified chat id may be anyone's"
        );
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

    pub(super) async fn seed_link(st: &FrontState, user: &str) {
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
            json!({"offset": 0, "timeout": 25, "allowed_updates": ["message", "callback_query"]})
        );
        assert_eq!(calls[1].0, "sendMessage");
        assert_eq!(calls[1].1["reply_parameters"]["message_id"], 99);
        assert_eq!(calls[1].1["chat_id"], 42);
        assert!(calls[1].1["text"].as_str().unwrap().starts_with("Posted as a comment."));
    }
}
