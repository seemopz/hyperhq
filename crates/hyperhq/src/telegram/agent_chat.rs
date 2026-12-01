//! Chatting with an agent from Telegram: each person has at most one HyperHQ chat open here. Their
//! messages go through the worker's chat routes as that person, and `relay_loop` passes the
//! agent's answers on (design: docs/telegram-chat.md, slice 5).

use std::time::Instant;

use super::*;

/// Starts the data of a button that picks an agent; the agent's id follows.
pub(super) const AGENT: &str = "c:";
/// The most agents offered as buttons; the rest are started by name.
const MAX_AGENTS: usize = 40;
const NO_AGENT: &str = "There is no agent you can chat with right now.";
pub(super) const CLOSED: &str = "This chat is no longer open. Start a new one with /chat.";
const NO_ACCESS: &str = "You can't write in this chat any more. /stop ends it.";
const UNSURE: &str = "Something went wrong. The agent may still see your message; \
                      check the chat in HyperHQ before you send it again.";
pub(super) const TOO_EARLY: &str = "Your last /chat had not started a chat when you wrote this, so nothing was sent. \
                                    Choose an agent, or send your message again.";
/// How long the person needs at least to get and read the bot's answer.
const READ_MS: i64 = 2000;

/// The chat a person has open in Telegram (a `telegram_chats` row).
#[derive(Clone, Debug)]
pub(super) struct Open {
    user_id: String,
    chat_id: String,
    company: String,
    pub(super) hq_chat: String,
    agent: String,
    /// When their last message was sent, while its answers are passed on; 0: they are not.
    follow_ms: i64,
    /// The last answer passed on. Ids are UUIDv7: a later answer has a greater one.
    last_id: String,
}

/// The rows matching `filter`, which uses the parameters `p`.
fn rows(c: &rusqlite::Connection, filter: &str, p: &[&str]) -> rusqlite::Result<Vec<Open>> {
    c.prepare(&format!(
        "SELECT user_id, chat_id, company, hq_chat, agent, follow_ms, last_id FROM telegram_chats
         WHERE {filter}"
    ))?
    .query_map(rusqlite::params_from_iter(p), |r| {
        Ok(Open {
            user_id: r.get(0)?,
            chat_id: r.get(1)?,
            company: r.get(2)?,
            hq_chat: r.get(3)?,
            agent: r.get(4)?,
            follow_ms: r.get(5)?,
            last_id: r.get(6)?,
        })
    })?
    .collect()
}

/// The chat the person has open in this Telegram chat with bot `bot`.
pub(super) async fn open_chat(st: &FrontState, bot: &str, chat: &str, user: &str) -> anyhow::Result<Option<Open>> {
    let (bot, chat, user) = (bot.to_owned(), chat.to_owned(), user.to_owned());
    st.db
        .call(move |c| Ok(rows(c, "bot_id=?1 AND chat_id=?2 AND user_id=?3", &[&bot, &chat, &user])?.pop()))
        .await
}

/// Sets `follow_ms` if it is still `only_if` (no newer message was sent).
async fn follow(st: &FrontState, o: &Open, ms: i64, only_if: i64) -> anyhow::Result<()> {
    let (user, hq_chat) = (o.user_id.clone(), o.hq_chat.clone());
    st.db
        .call(move |c| {
            c.execute(
                "UPDATE telegram_chats SET follow_ms=?3 WHERE user_id=?1 AND hq_chat=?2 AND follow_ms=?4",
                params![user, hq_chat, ms, only_if],
            )?;
            Ok(())
        })
        .await
}

/// The company, the person as the directory knows them now, and the agents (id, name) they can
/// chat with. `Err`: what the bot says when they can't be read.
async fn agents(
    st: &FrontState,
    user: User,
    directory_id: Option<String>,
) -> Result<(String, User, Vec<(String, String)>), &'static str> {
    let company = match crate::front::the_company(&st.db).await {
        Ok(Some(c)) => c,
        Ok(None) => return Err(NO_AGENT),
        Err(e) => {
            tracing::error!("telegram: finding the company: {e:#}");
            return Err(TRY_LATER);
        }
    };
    let user = recheck(st, &company, user, directory_id).await?;
    let read = get_as(st, &company, &user, "/agents");
    let list = match tokio::time::timeout(WORKER_TIMEOUT, read).await {
        Ok(Ok(list)) => list.unwrap_or_default(),
        Ok(Err(e)) => {
            tracing::warn!(user = %user.id, %company, "telegram: reading the agents: {e:#}");
            return Err(TRY_LATER);
        }
        Err(_) => {
            tracing::warn!(user = %user.id, %company, "telegram: no agents within {WORKER_TIMEOUT:?}");
            return Err(TRY_LATER);
        }
    };
    let found = list
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["paused"] != true)
        // Nobody else's personal agent.
        .filter(|a| a["owner_user_id"].as_str().is_none_or(|owner| owner == user.id))
        .filter_map(|a| Some((a["id"].as_str()?.to_owned(), a["name"].as_str()?.to_owned())))
        .collect();
    Ok((company, user, found))
}

/// `text` with one button per agent, two in a row.
fn menu(mut text: String, agents: &[(String, String)]) -> Reply {
    if agents.is_empty() {
        return NO_AGENT.into();
    }
    if agents.len() > MAX_AGENTS {
        text.push_str(" For an agent that is not listed, send /chat and its name.");
    }
    let buttons: Vec<serde_json::Value> = agents
        .iter()
        .take(MAX_AGENTS)
        .map(|(id, name)| json!({"text": name, "callback_data": format!("{AGENT}{id}")}))
        .collect();
    Reply {
        text,
        keyboard: Some(json!({"inline_keyboard": buttons.chunks(2).collect::<Vec<_>>()})),
    }
}

/// Whether the person wrote this (`written`: the end of its second) before they could know that
/// their last `/chat` started no chat. It was meant for that agent, so it must not go to the open
/// chat or answer a question.
pub(super) fn too_early(st: &FrontState, user: &str, written: i64) -> bool {
    let unstarted = st.telegram.unstarted.lock().unwrap();
    unstarted.get(user).is_some_and(|t| written - 999 <= t + READ_MS)
}

/// Remembers for `too_early` whether a `/chat` or a press started a chat.
fn note_start(st: &FrontState, user: &str, started: bool) {
    let mut unstarted = st.telegram.unstarted.lock().unwrap();
    if started {
        unstarted.remove(user);
    } else {
        unstarted.insert(user.to_owned(), crate::db::now_ms());
    }
}

/// `/chat`: offers the agents, or starts a chat with the one called `name`.
pub(super) async fn start(
    st: &FrontState,
    bot: &str,
    chat: &str,
    user: User,
    directory_id: Option<String>,
    name: &str,
) -> Reply {
    let uid = user.id.clone();
    let started = start_named(st, bot, chat, user, directory_id, name).await;
    note_start(st, &uid, started.is_ok());
    started.map_or_else(|r| r, Reply::from)
}

/// `Err`: no chat was started.
async fn start_named(
    st: &FrontState,
    bot: &str,
    chat: &str,
    user: User,
    directory_id: Option<String>,
    name: &str,
) -> Result<String, Reply> {
    let (company, user, agents) = agents(st, user, directory_id).await?;
    let name = name.strip_prefix('@').unwrap_or(name);
    if name.is_empty() {
        return Err(menu("Who do you want to chat with?".into(), &agents));
    }
    let Some(agent) = agents.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)) else {
        let text = format!("You can't chat with {} right now. Choose an agent:", cut(name, 80));
        return Err(menu(text, &agents));
    };
    Ok(begin(st, bot, chat, &company, &user, agent).await?)
}

/// A press on one of `menu`'s buttons; returns like `press`. The agent is looked up again.
pub(super) async fn start_picked(
    st: &FrontState,
    bot: &str,
    chat: &str,
    user: User,
    directory_id: Option<String>,
    id: &str,
) -> (String, bool) {
    let uid = user.id.clone();
    let started = async {
        let (company, user, agents) = agents(st, user, directory_id).await?;
        let Some(agent) = agents.iter().find(|(i, _)| i == id) else {
            return Err("You can't chat with this agent right now.".to_owned());
        };
        begin(st, bot, chat, &company, &user, agent).await
    };
    let started = started.await;
    note_start(st, &uid, started.is_ok());
    match started {
        Ok(text) => (text, true),
        Err(text) => (text, false),
    }
}

/// Starts a new chat with `agent` (id, name). Only when that worked does it replace the open one.
async fn begin(
    st: &FrontState,
    bot: &str,
    chat: &str,
    company: &str,
    user: &User,
    agent: &(String, String),
) -> Result<String, String> {
    let (id, name) = agent;
    let res = match post_as(st, company, user, "/chats", json!({ "agent_id": id }), WORKER_TIMEOUT).await {
        Ok(Some(r)) => r,
        Ok(None) | Err(()) => return Err(TRY_LATER.into()),
    };
    let created = res.json::<serde_json::Value>().unwrap_or_default();
    let hq_chat = match (res.status, created["id"].as_str()) {
        (StatusCode::CREATED, Some(hq_chat)) => hq_chat.to_owned(),
        (StatusCode::FORBIDDEN | StatusCode::NOT_FOUND, _) => {
            return Err(format!("You can't start a chat with {name}."));
        }
        (status, _) => {
            tracing::warn!(user = %user.id, %company, agent = %id, %status, "telegram chat: worker refused");
            return Err(TRY_LATER.into());
        }
    };
    let row = [&user.id, bot, chat, company, &hq_chat, name].map(str::to_owned);
    let replaced = st
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            let old = tx
                .query_row(
                    "SELECT company, hq_chat FROM telegram_chats WHERE user_id=?1",
                    [&row[0]],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;
            tx.execute(
                "INSERT OR REPLACE INTO telegram_chats(user_id, bot_id, chat_id, company, hq_chat, agent)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params_from_iter(&row),
            )?;
            tx.commit()?;
            Ok(old)
        })
        .await;
    match replaced {
        Ok(Some((company, old))) => close(st, &company, user, &old).await,
        Ok(None) => {}
        Err(e) => {
            tracing::error!(user = %user.id, "telegram: saving the open chat: {e:#}");
            return Err(TRY_LATER.into());
        }
    }
    Ok(format!("Your messages now go to {name}. /stop ends the chat."))
}

/// Ends the chat's process. Best effort: it ends by itself after a quiet spell.
async fn close(st: &FrontState, company: &str, user: &User, hq_chat: &str) {
    let uri = format!("/chats/{hq_chat}/close");
    if let Ok(Some(r)) = post_as(st, company, user, &uri, json!({}), WORKER_TIMEOUT).await
        && !r.status.is_success()
    {
        tracing::warn!(user = %user.id, %company, %uri, status = %r.status, "telegram chat: not closed");
    }
}

/// `/stop`: forgets the open chat first, so nothing more goes either way, then closes it. There is
/// no directory check: an outdated role can do no harm by ending the person's own chat.
pub(super) async fn stop(st: &FrontState, bot: &str, chat: &str, user: &User) -> Reply {
    let forgotten = async {
        let Some(open) = open_chat(st, bot, chat, &user.id).await? else {
            return Ok(None);
        };
        let uid = user.id.clone();
        st.db
            .call(move |c| Ok(c.execute("DELETE FROM telegram_chats WHERE user_id=?1", [uid])?))
            .await?;
        anyhow::Ok(Some(open))
    };
    match forgotten.await {
        Ok(Some(open)) => {
            close(st, &open.company, user, &open.hq_chat).await;
            format!(
                "The chat with {} has ended. You can still read it in HyperHQ.",
                open.agent
            )
            .into()
        }
        Ok(None) => "No chat is open. Start one with /chat.".into(),
        Err(e) => {
            tracing::error!(user = %user.id, "telegram: ending the chat: {e:#}");
            TRY_LATER.into()
        }
    }
}

/// The chat as the person sees it. `None`: they may not see it, or it is gone.
async fn read_chat(st: &FrontState, o: &Open, user: &User) -> anyhow::Result<Option<serde_json::Value>> {
    let uri = format!("/chats/{}", o.hq_chat);
    let read = get_as(st, &o.company, user, &uri);
    tokio::time::timeout(WORKER_TIMEOUT, read)
        .await
        .context("the worker did not answer in time")?
}

/// The agent's answers (id, text) in a chat that was read.
fn answers(chat: &serde_json::Value) -> impl Iterator<Item = (&str, &str)> {
    let messages = chat["messages"].as_array().into_iter().flatten();
    messages
        .filter(|m| m["role"] == "agent")
        .filter_map(|m| Some((m["id"].as_str()?, m["body"].as_str()?)))
}

/// Starts following the chat for a new message and marks the answers up to `seen` as passed on.
/// Returns the old and the new `follow_ms`; `None`: the chat is no longer open.
async fn follow_new(st: &FrontState, o: &Open, seen: String) -> anyhow::Result<Option<(i64, i64)>> {
    let (user, hq_chat) = (o.user_id.clone(), o.hq_chat.clone());
    st.db
        .call(move |c| {
            let tx = c.transaction()?;
            let before = tx
                .query_row(
                    "SELECT follow_ms FROM telegram_chats WHERE user_id=?1 AND hq_chat=?2",
                    [&user, &hq_chat],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?;
            let Some(before) = before else { return Ok(None) };
            // A new value each time, so that the loop can tell the messages apart.
            let now = crate::db::now_ms().max(before + 1);
            tx.execute(
                "UPDATE telegram_chats SET follow_ms=?2, last_id=max(last_id, ?3) WHERE user_id=?1",
                params![user, now, seen],
            )?;
            tx.commit()?;
            Ok(Some((before, now)))
        })
        .await
}

/// Sends the person's message to the agent. `None`: it was accepted, and the answer follows.
pub(super) async fn say(
    st: &FrontState,
    open: &Open,
    user: User,
    directory_id: Option<String>,
    text: &str,
) -> Option<Reply> {
    let user = match recheck(st, &open.company, user, directory_id).await {
        Ok(u) => u,
        Err(text) => return Some(text.into()),
    };
    // Answers from while the chat was not followed stay in HyperHQ: here they would look like
    // answers to this message.
    let mut seen = String::new();
    if open.follow_ms == 0 {
        match read_chat(st, open, &user).await {
            Ok(Some(chat)) => seen = answers(&chat).map(|(id, _)| id).max().unwrap_or_default().to_owned(),
            Ok(None) => return Some(NO_ACCESS.into()),
            Err(e) => {
                tracing::warn!(user = %user.id, chat = %open.hq_chat, "telegram: reading the chat: {e:#}");
                return Some(TRY_LATER.into());
            }
        }
    }
    // Before the message is posted, so that no answer is missed. The chat may have been unlinked
    // since it was looked up.
    let (before, now) = match follow_new(st, open, seen).await {
        Ok(Some(times)) => times,
        Ok(None) => return Some(CLOSED.into()),
        Err(e) => {
            tracing::error!(user = %user.id, "telegram: following the chat: {e:#}");
            return Some(TRY_LATER.into());
        }
    };
    let uri = format!("/chats/{}/messages", open.hq_chat);
    let body = json!({ "body": text });
    let refused = match post_as(st, &open.company, &user, &uri, body, WORKER_TIMEOUT).await {
        Ok(Some(r)) if r.status.is_success() => return None,
        Ok(None) => {
            let text = "HyperHQ did not answer in time. The agent may still get your message; \
                        check the chat in HyperHQ before you send it again.";
            return Some(text.into());
        }
        Ok(Some(r)) => match (r.status, error_of(&r)) {
            (StatusCode::BAD_REQUEST, Some(e)) => format!("Not delivered: {e}."),
            (StatusCode::FORBIDDEN | StatusCode::NOT_FOUND, _) => NO_ACCESS.into(),
            // The worker saves a message before it starts the process, which may have failed.
            (status, _) => {
                tracing::warn!(user = %user.id, %uri, %status, "telegram chat: worker refused");
                UNSURE.into()
            }
        },
        Err(()) => UNSURE.into(),
    };
    if let Err(e) = follow(st, open, before, now).await {
        tracing::error!(user = %user.id, "telegram: no longer following the chat: {e:#}");
    }
    Some(refused.into())
}

/// A closed chat may finish its answer for up to 30 s, and starting one may take as long.
#[cfg(not(test))]
const GRACE: Duration = Duration::from_secs(60);
#[cfg(test)]
const GRACE: Duration = Duration::from_millis(200);
/// Telegram takes 4096 characters; counting bytes is always on the safe side.
const PART: usize = 4000;

/// What the loop remembers about a followed chat.
#[derive(Default)]
struct Follow {
    /// The answer being sent and how many of its parts are done.
    sending: (String, usize),
    /// Since when the process has been gone, and for which message (`follow_ms`).
    gone: Option<(i64, Instant)>,
    /// After trouble: the pause in seconds, and when to go on.
    pause: u64,
    again: Option<Instant>,
}

/// Telegram's 429: the seconds it wants us to wait.
#[derive(Debug)]
struct FloodWait(u64);
impl std::fmt::Display for FloodWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Telegram answered 429, wait {} s", self.0)
    }
}
impl std::error::Error for FloodWait {}

/// Passes the agents' answers on to Telegram, until the process ends.
pub async fn relay_loop(st: Arc<FrontState>) {
    let (http, mut follows) = (poll_client(), HashMap::new());
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        relay_once(&st, &http, &mut follows).await;
    }
}

/// One round over the followed chats. Each runs on its own: trouble or a panic in one only pauses
/// that one.
// shortcut: one chat after the other, go parallel when a slow one delays too many people
async fn relay_once(st: &Arc<FrontState>, http: &reqwest::Client, follows: &mut HashMap<String, Follow>) {
    let Some((api, token)) = st.notifier.telegram() else {
        return;
    };
    let bot = crate::notify::bot_id(&token).to_owned();
    let open = match st
        .db
        .call(move |c| Ok(rows(c, "bot_id=?1 AND follow_ms>0", &[&bot])?))
        .await
    {
        Ok(open) => open,
        Err(e) => {
            tracing::error!("telegram: reading the followed chats: {e:#}");
            return;
        }
    };
    follows.retain(|id, _| open.iter().any(|o| o.hq_chat == *id));
    for o in open {
        let id = o.hq_chat.clone();
        let mut f = follows.remove(&id).unwrap_or_default();
        if f.again.is_none_or(|t| t <= Instant::now()) {
            let (st, http, api, token) = (st.clone(), http.clone(), api.clone(), token.clone());
            let round = tokio::spawn(async move {
                let result = relay(&st, &http, &api, &token, &o, &mut f).await;
                (f, result)
            });
            f = match round.await {
                Ok((f, Ok(()))) => Follow {
                    pause: 0,
                    again: None,
                    ..f
                },
                Ok((mut f, Err(e))) => {
                    if f.pause == 0 {
                        tracing::warn!(chat = %id, "telegram: passing on answers, trying again: {e:#}");
                    }
                    f.pause = (f.pause * 2).clamp(2, 60);
                    let wait = e.downcast_ref::<FloodWait>().map_or(0, |w| w.0).max(f.pause);
                    f.again = Some(Instant::now() + Duration::from_secs(wait));
                    f
                }
                Err(e) => {
                    tracing::error!(chat = %id, "telegram: passing on answers panicked: {e}");
                    Follow {
                        again: Some(Instant::now() + Duration::from_secs(60)),
                        ..Default::default()
                    }
                }
            };
        }
        follows.insert(id, f);
    }
}

/// Sends the next part of the next answer in `o`, or stops following it once its process is gone.
async fn relay(
    st: &FrontState,
    http: &reqwest::Client,
    api: &str,
    token: &str,
    o: &Open,
    f: &mut Follow,
) -> anyhow::Result<()> {
    let bot = crate::notify::bot_id(token);
    // As the person, every time: whoever lost the link or their access gets nothing more.
    let user = match linked_person(st, &o.chat_id).await? {
        Some((u, _)) if u.id == o.user_id => u,
        _ => return follow(st, o, 0, o.follow_ms).await,
    };
    let Some(v) = read_chat(st, o, &user).await? else {
        return follow(st, o, 0, o.follow_ms).await;
    };
    // During the read, the chat may have been stopped or unlinked, or a newer message sent.
    let now = open_chat(st, bot, &o.chat_id, &o.user_id).await?;
    if now.is_none_or(|n| n.hq_chat != o.hq_chat || n.follow_ms != o.follow_ms) {
        return Ok(());
    }
    let next = answers(&v).filter(|(id, _)| *id > o.last_id.as_str()).min();
    if let Some((id, body)) = next {
        f.gone = None;
        if f.sending.0 != id {
            f.sending = (id.to_owned(), 0);
        }
        #[cfg(test)]
        assert!(body != "panic-test", "test-only panic");
        let text = format!("{}: {body}", o.agent);
        let parts = parts(&text);
        if let Some(part) = parts.get(f.sending.1) {
            let sent = send_text(http, api, token, &o.chat_id, part).await?;
            f.sending.1 += 1;
            if let Some(message_id) = sent {
                // So that a reply to it finds the chat.
                let m = crate::notify::Message {
                    company: o.company.clone(),
                    kind: "chat".into(),
                    text: String::new(),
                    task_id: None,
                    link: None,
                    ref_id: Some(o.hq_chat.clone()),
                    choices: None,
                };
                crate::notify::record_sent(st, bot.to_owned(), o.chat_id.clone(), message_id, &o.user_id, &m).await;
            }
        }
        if f.sending.1 >= parts.len() {
            let (user, hq_chat, id) = (o.user_id.clone(), o.hq_chat.clone(), id.to_owned());
            st.db
                .call(move |c| {
                    Ok(c.execute(
                        "UPDATE telegram_chats SET last_id=?3 WHERE user_id=?1 AND hq_chat=?2",
                        params![user, hq_chat, id],
                    )?)
                })
                .await?;
        }
        return Ok(());
    }
    if v["live"] == true {
        f.gone = None;
        return Ok(());
    }
    let since = match f.gone {
        Some((message, since)) if message == o.follow_ms => since,
        _ => Instant::now(),
    };
    f.gone = Some((o.follow_ms, since));
    if since.elapsed() < GRACE {
        return Ok(());
    }
    let last = v["messages"].as_array().and_then(|m| m.last());
    if last.is_some_and(|m| m["role"] == "user") {
        let text = format!(
            "{} stopped without answering. Send your message again, or check the chat in HyperHQ.",
            o.agent
        );
        send_text(http, api, token, &o.chat_id, &text).await?;
    }
    follow(st, o, 0, o.follow_ms).await
}

/// Splits `text` into parts Telegram takes, at a line break if one is in a part's second half.
fn parts(text: &str) -> Vec<&str> {
    let (mut out, mut rest) = (Vec::new(), text);
    while rest.len() > PART {
        let mut end = PART;
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        if let Some(line) = rest[..end].rfind('\n').filter(|i| *i >= PART / 2) {
            end = line + 1;
        }
        let (part, after) = rest.split_at(end);
        out.push(part);
        rest = after;
    }
    out.push(rest);
    out
}

/// Sends plain text and returns the id of the message. `None`: Telegram refuses this message for
/// good (400, or 403 when the person blocked the bot). `Err`: worth another try.
async fn send_text(
    http: &reqwest::Client,
    api: &str,
    token: &str,
    chat: &str,
    text: &str,
) -> anyhow::Result<Option<i64>> {
    let r = http
        .post(format!("{api}/bot{token}/sendMessage"))
        .json(&json!({"chat_id": chat, "text": text, "link_preview_options": {"is_disabled": true}}))
        .send()
        .await
        // The URL carries the token.
        .map_err(|e| e.without_url())?;
    let status = r.status();
    let v: serde_json::Value = r.json().await.unwrap_or_default();
    match status {
        StatusCode::TOO_MANY_REQUESTS => Err(FloodWait(v["parameters"]["retry_after"].as_u64().unwrap_or(5)).into()),
        StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN => {
            tracing::warn!(%chat, "telegram: an answer was refused with {status}: {}", v["description"]);
            Ok(None)
        }
        s => {
            anyhow::ensure!(s.is_success(), "Telegram answered {s}");
            Ok(v["result"]["message_id"].as_i64())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{asked_in_chat, handle, mock_api, pressed, question, seed, seed_link, upd, user_id};
    use super::*;
    use crate::front::tests::state_with_telegram;
    use axum::routing::get;
    use serde_json::Value;

    /// A worker with agents and chats, as far as Telegram uses them.
    #[derive(Default)]
    struct Hq {
        /// Every POST: path and body.
        posts: Vec<(String, Value)>,
        /// What creating a chat, or posting a message, answers instead of success.
        refuse: Option<(u16, Value)>,
        /// Messages are never answered.
        hang: bool,
        /// What `GET /chats/{id}` answers.
        chat: Value,
        /// SQL that runs on the front's database during that read.
        during_read: &'static str,
        /// For every POST: its path, and the open chat with its `follow_ms` at that moment.
        open_at: Vec<(String, Option<(String, i64)>)>,
        /// Who read or wrote.
        users: std::collections::BTreeSet<String>,
        inbox: Vec<Value>,
    }

    fn hq(st: &FrontState) -> Arc<Mutex<Hq>> {
        let hq = Arc::new(Mutex::new(Hq {
            chat: json!({"live": true, "messages": []}),
            ..Default::default()
        }));
        let (h1, h2, h3, front) = (hq.clone(), hq.clone(), hq.clone(), st.db.clone());
        let db = st.db.clone();
        let who = |h: &HeaderMap| h["x-hyperhq-user-id"].to_str().unwrap().to_owned();
        let posted = post(
            move |uri: axum::http::Uri, headers: HeaderMap, Json(b): Json<Value>| async move {
                let path = uri.path().to_owned();
                let open = db
                    .call(|c| {
                        let q = "SELECT hq_chat, follow_ms FROM telegram_chats";
                        Ok(c.query_row(q, [], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
                    })
                    .await
                    .unwrap();
                let (hang, answer) = {
                    let mut h = h1.lock().unwrap();
                    h.open_at.push((path.clone(), open));
                    h.users.insert(who(&headers));
                    h.posts.push((path.clone(), b));
                    let n = h.posts.iter().filter(|(p, _)| p == "/chats").count();
                    let answer = match (path.as_str(), &h.refuse) {
                        (p, _) if p.ends_with("/close") => (204, Value::Null),
                        (_, Some(refuse)) => refuse.clone(),
                        ("/chats", _) => (201, json!({"id": format!("hq{n}")})),
                        (p, _) if p.ends_with("/comments") => (201, json!({"answered": true})),
                        _ => (202, Value::Null),
                    };
                    (h.hang, answer)
                };
                if hang {
                    std::future::pending::<()>().await;
                }
                (StatusCode::from_u16(answer.0).unwrap(), Json(answer.1))
            },
        );
        let agents = json!([
            {"id": "a-nova", "name": "nova", "paused": false, "owner_user_id": null},
            {"id": "a-atlas", "name": "atlas", "paused": false},
            {"id": "a-zzz", "name": "sleepy", "paused": true, "owner_user_id": null},
            {"id": "a-bob", "name": "bobs", "paused": false, "owner_user_id": "bob"},
        ]);
        let app = Router::new()
            .route("/agents", get(move || async move { Json(agents) }))
            .route(
                "/inbox",
                get(move || async move { Json(h2.lock().unwrap().inbox.clone()) }),
            )
            .route(
                "/tasks/{id}",
                get(|| async { Json(json!({"task": {"title": "T", "status": "blocked"}})) }),
            )
            .route(
                "/chats/{id}",
                get(move |headers: HeaderMap| async move {
                    let (v, sql) = {
                        let mut h = h3.lock().unwrap();
                        h.users.insert(who(&headers));
                        (h.chat.clone(), h.during_read)
                    };
                    front.call(move |c| Ok(c.execute_batch(sql)?)).await.unwrap();
                    let status = v["status"].as_u64().unwrap_or(200) as u16;
                    (StatusCode::from_u16(status).unwrap(), Json(v))
                }),
            )
            .route("/chats", posted.clone())
            .route("/chats/{id}/{what}", posted.clone())
            .route("/tasks/{id}/comments", posted);
        std::fs::create_dir_all(&st.cfg.run_dir).unwrap();
        let l = crate::uds::bind_exclusive(&st.cfg.worker_socket("one")).unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        hq
    }

    /// Sends `text` from Ada's chat, as a reply to message `reply` if given.
    async fn write(st: &FrontState, text: &str, reply: Option<i64>) -> Option<String> {
        handle(st, "123", &upd("private", 42, Some(text), reply)).await
    }

    async fn open(st: &FrontState, ada: &str) -> Option<Open> {
        open_chat(st, "123", "42", ada).await.unwrap()
    }

    async fn fixture() -> (tempfile::TempDir, Arc<FrontState>, Arc<Mutex<Hq>>, String) {
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), mock_api().await).await;
        let hq = hq(&st);
        let ada = seed(&st).await;
        (dir, st, hq, ada)
    }

    const NOVA: &str = "Your messages now go to nova. /stop ends the chat.";

    #[tokio::test]
    async fn chat_offers_the_agents_and_starts_one() {
        let (_d, st, hq, ada) = fixture().await;
        let r = super::super::handle(&st, "123", &upd("private", 42, Some("/chat"), None))
            .await
            .unwrap();
        assert_eq!(
            r.keyboard.unwrap()["inline_keyboard"],
            json!([[{"text": "nova", "callback_data": "c:a-nova"}, {"text": "atlas", "callback_data": "c:a-atlas"}]]),
            "neither a paused agent nor someone else's"
        );
        for name in ["sleepy", "bobs", "nobody"] {
            let r = write(&st, &format!("/chat {name}"), None).await.unwrap();
            assert!(r.starts_with(&format!("You can't chat with {name} right now.")), "{r}");
        }
        for id in ["a-zzz", "a-bob", "x"] {
            let r = press(&st, "123", &pressed(60, &format!("c:{id}"))).await;
            assert_eq!(r, Some(("You can't chat with this agent right now.".into(), false)));
        }
        assert!(hq.lock().unwrap().posts.is_empty() && open(&st, &ada).await.is_none());

        assert_eq!(write(&st, "/Chat@hq_bot @Nova", None).await.as_deref(), Some(NOVA));
        assert_eq!(open(&st, &ada).await.unwrap().hq_chat, "hq1");
        // A start that fails keeps the open chat, one that works replaces and closes it.
        hq.lock().unwrap().refuse = Some((403, Value::Null));
        let r = press(&st, "123", &pressed(60, "c:a-atlas")).await;
        assert_eq!(r, Some(("You can't start a chat with atlas.".into(), false)));
        assert_eq!(open(&st, &ada).await.unwrap().hq_chat, "hq1");
        hq.lock().unwrap().refuse = None;
        let r = press(&st, "123", &pressed(60, "c:a-atlas")).await.unwrap();
        assert!(r.0.contains("go to atlas") && r.1, "{r:?}");
        let now = open(&st, &ada).await.unwrap();
        assert_eq!((now.hq_chat.as_str(), now.agent.as_str()), ("hq3", "atlas"));
        let posts = hq.lock().unwrap().posts.clone();
        assert_eq!(posts[0], ("/chats".into(), json!({"agent_id": "a-nova"})));
        assert_eq!(posts.last().unwrap().0, "/chats/hq1/close");
    }

    #[test]
    fn a_long_menu_fits_telegrams_limits() {
        let agents: Vec<_> = (0..60).map(|_| (crate::db::new_id(), "n".repeat(64))).collect();
        let r = menu("Who?".into(), &agents);
        assert!(r.text.ends_with("send /chat and its name."), "{}", r.text);
        let k = r.keyboard.unwrap();
        let buttons: Vec<&Value> = k["inline_keyboard"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|row| row.as_array().unwrap())
            .collect();
        assert_eq!(buttons.len(), MAX_AGENTS);
        assert!(buttons.iter().all(|b| b["callback_data"].as_str().unwrap().len() <= 64));
        assert!(menu("Who?".into(), &[]).keyboard.is_none());
    }

    #[tokio::test]
    async fn messages_go_to_the_agent_until_stop() {
        let (_d, st, hq, ada) = fixture().await;
        hq.lock().unwrap().inbox = vec![question("a1", 100)];
        asked_in_chat(&st, &ada, &["a1"]).await;
        st.db
            .call({
                let ada = ada.clone();
                move |c| {
                    c.execute_batch(&format!(
                        "INSERT INTO telegram_sent VALUES('123', '42', 70, 'one', NULL, 'chat', '{ada}', 0, 'hq1');
                         INSERT INTO telegram_sent VALUES('123', '42', 71, 'one', NULL, 'chat', '{ada}', 0, 'old');"
                    ))?;
                    Ok(())
                }
            })
            .await
            .unwrap();
        let ended = Some("This chat is no longer open. Start a new one with /chat.".to_owned());
        assert_eq!(write(&st, "hi", Some(70)).await, ended, "before the chat");
        write(&st, "/chat nova", None).await;
        hq.lock().unwrap().posts.clear();

        // The agent gets it despite the open question, and replies to its answers too.
        assert_eq!(write(&st, "How far is the backup?", None).await, None);
        assert_eq!(write(&st, "And now?", Some(70)).await, None);
        assert_eq!(write(&st, "And now?", Some(71)).await, ended, "another chat's answer");
        let text = write(&st, "sda1", Some(30)).await.unwrap();
        assert!(
            text.starts_with("Posted as a comment."),
            "a notification's reply: {text}"
        );
        assert_eq!(write(&st, "/compact", None).await.as_deref(), Some(UNKNOWN_COMMAND));
        assert_eq!(write(&st, "/compact", Some(70)).await.as_deref(), Some(UNKNOWN_COMMAND));
        let said = |text: &str| ("/chats/hq1/messages".to_owned(), json!({ "body": text }));
        let comment = ("/tasks/a1/comments".to_owned(), json!({"body": "sda1"}));
        assert_eq!(
            hq.lock().unwrap().posts.clone(),
            [said("How far is the backup?"), said("And now?"), comment]
        );

        // As a reply, the commands are still commands: here to a notification.
        hq.lock().unwrap().posts.clear();
        let r = write(&st, "/stop", Some(30)).await;
        assert_eq!(
            r.as_deref(),
            Some("The chat with nova has ended. You can still read it in HyperHQ.")
        );
        assert!(open(&st, &ada).await.is_none());
        assert_eq!(
            hq.lock().unwrap().posts.clone(),
            [("/chats/hq1/close".to_owned(), json!({}))]
        );
        {
            let h = hq.lock().unwrap();
            for (path, open) in &h.open_at {
                match path.as_str() {
                    "/chats/hq1/messages" => assert!(open.as_ref().unwrap().1 > 0, "followed before the post"),
                    "/chats/hq1/close" => assert_eq!(*open, None, "forgotten before it is closed"),
                    _ => {}
                }
            }
            assert_eq!(h.users.iter().collect::<Vec<_>>(), [&ada], "always as Ada");
        }
        let r = write(&st, "/stop", Some(70)).await;
        assert_eq!(r.as_deref(), Some("No chat is open. Start one with /chat."));
        let r = write(&st, "sda1", None).await.unwrap();
        assert!(r.contains("Nova asks: which disk for a1?"), "the question again: {r}");
    }

    #[tokio::test]
    async fn a_message_that_is_not_accepted_is_explained() {
        let (_d, st, hq, ada) = fixture().await;
        write(&st, "/chat nova", None).await;
        let cases = [
            (
                400,
                json!({"error": "agent nova is paused"}),
                "Not delivered: agent nova is paused.",
            ),
            (404, Value::Null, NO_ACCESS),
            (500, Value::Null, UNSURE),
        ];
        for (code, body, says) in cases {
            hq.lock().unwrap().refuse = Some((code, body));
            assert_eq!(write(&st, "hi", None).await.as_deref(), Some(says));
            assert_eq!(
                open(&st, &ada).await.unwrap().follow_ms,
                0,
                "{code}: nothing to wait for"
            );
        }
        hq.lock().unwrap().hang = true;
        let r = write(&st, "hi", None).await.unwrap();
        assert!(r.contains("may still get your message"), "{r}");
        let followed = open(&st, &ada).await.unwrap().follow_ms;
        assert!(followed > 0, "so its answer is passed on");
        // A refusal goes back to following the message before.
        {
            let mut h = hq.lock().unwrap();
            h.hang = false;
            h.refuse = Some((400, json!({"error": "busy"})));
        }
        assert_eq!(write(&st, "hi", None).await.as_deref(), Some("Not delivered: busy."));
        assert_eq!(open(&st, &ada).await.unwrap().follow_ms, followed);
        hq.lock().unwrap().hang = true;
        // `/stop` works even when the worker does not answer.
        let r = write(&st, "/stop", None).await.unwrap();
        assert!(r.contains("has ended") && open(&st, &ada).await.is_none(), "{r}");
    }

    /// Like `write`, for a message written `secs` from now.
    async fn write_in(st: &FrontState, text: &str, secs: i64) -> Option<String> {
        let mut u = upd("private", 42, Some(text), None);
        u["message"]["date"] = (crate::db::now_ms() / 1000 + secs).into();
        handle(st, "123", &u).await
    }

    #[tokio::test]
    async fn a_message_written_before_a_failed_start_was_known_goes_nowhere() {
        let (_d, st, hq, ada) = fixture().await;
        hq.lock().unwrap().inbox = vec![question("a1", 100)];
        asked_in_chat(&st, &ada, &["a1"]).await;
        // Meant for the agent, not as the answer to the open question. A menu starts nothing either.
        for failed in ["/chat nobody", "/chat"] {
            write(&st, failed, None).await;
            assert_eq!(write_in(&st, "hello", 0).await.as_deref(), Some(TOO_EARLY), "{failed}");
        }
        assert!(hq.lock().unwrap().posts.is_empty());

        // Once a chat has started, messages go there.
        write(&st, "/chat nova", None).await;
        assert_eq!(write_in(&st, "hello", 0).await, None);
        // Meant for atlas, not for nova, whose chat stays open.
        for by_button in [false, true] {
            hq.lock().unwrap().refuse = Some((403, Value::Null));
            if by_button {
                press(&st, "123", &pressed(60, "c:a-atlas")).await;
            } else {
                write(&st, "/chat atlas", None).await;
            }
            {
                let mut h = hq.lock().unwrap();
                h.refuse = None;
                h.posts.clear();
            }
            assert_eq!(write_in(&st, "deploy now", 0).await.as_deref(), Some(TOO_EARLY));
            assert!(hq.lock().unwrap().posts.is_empty());
            // After reading the bot's answer, the person means nova again.
            assert_eq!(write_in(&st, "status?", 10).await, None);
            assert_eq!(hq.lock().unwrap().posts[0].0, "/chats/hq1/messages");
        }
        // And without a chat, the question.
        write(&st, "/stop", None).await;
        let r = write_in(&st, "sda1", 10).await.unwrap();
        assert!(r.contains("which disk for a1?"), "{r}");
    }

    #[tokio::test]
    async fn answers_from_while_the_chat_was_not_followed_stay_in_hyperhq() {
        let (_d, st, hq, ada, sent, _) = following().await;
        let (http, mut f) = (poll_client(), HashMap::new());
        let now = open(&st, &ada).await.unwrap();
        follow(&st, &now, 0, now.follow_ms).await.unwrap();
        let mut messages = vec![msg("1", "user", "Delete it?"), msg("2", "agent", "Yes, delete it")];
        hq.lock().unwrap().chat = json!({"live": true, "messages": messages});
        assert_eq!(write(&st, "Is the backup done?", None).await, None);
        relay_once(&st, &http, &mut f).await;
        messages.extend([msg("3", "user", "Is the backup done?"), msg("4", "agent", "No")]);
        hq.lock().unwrap().chat = json!({"live": true, "messages": messages});
        relay_once(&st, &http, &mut f).await;
        assert_eq!(sent.lock().unwrap().clone(), ["nova: No"]);
        // While it is followed, an answer that has not arrived yet is not skipped.
        messages.push(msg("5", "agent", "Now it is"));
        hq.lock().unwrap().chat = json!({"live": true, "messages": messages});
        assert_eq!(write(&st, "thanks", None).await, None);
        relay_once(&st, &http, &mut f).await;
        assert_eq!(sent.lock().unwrap()[1..], ["nova: Now it is"]);
    }

    #[tokio::test]
    async fn a_chat_closed_or_out_of_reach_meanwhile_gets_no_message() {
        let (_d, st, hq, _ada) = fixture().await;
        write(&st, "/chat nova", None).await;
        hq.lock().unwrap().posts.clear();
        for (code, says) in [(403, NO_ACCESS), (500, TRY_LATER)] {
            hq.lock().unwrap().chat = json!({ "status": code });
            assert_eq!(write(&st, "hi", None).await.as_deref(), Some(says));
        }
        {
            let mut h = hq.lock().unwrap();
            h.chat = json!({"messages": []});
            h.during_read = "DELETE FROM telegram_chats";
        }
        assert_eq!(write(&st, "hi", None).await.as_deref(), Some(CLOSED));
        assert!(hq.lock().unwrap().posts.is_empty());
    }

    #[tokio::test]
    async fn the_chat_ends_with_the_link_and_belongs_to_one_bot() {
        let (_d, st, _hq, ada) = fixture().await;
        write(&st, "/chat nova", None).await;
        assert!(
            open_chat(&st, "999", "42", &ada).await.unwrap().is_none(),
            "another bot"
        );
        let uid = ada.clone();
        st.db.call(move |c| Ok(unlink(c, &uid, "t")?)).await.unwrap();
        assert!(open(&st, &ada).await.is_none());

        seed_link(&st, &ada).await;
        write(&st, "/chat nova", None).await;
        assert!(open(&st, &ada).await.is_some());
        let exp = crate::db::now_ms() + 60_000;
        st.telegram.codes.lock().unwrap().insert("c".into(), (ada.clone(), exp));
        link(&st, "c", 42).await.unwrap();
        assert!(open(&st, &ada).await.is_none(), "linked again");
    }

    type Sent = Arc<Mutex<Vec<String>>>;
    /// What Telegram answers next, and 200 once this is empty.
    type Next = Arc<Mutex<Vec<(u16, Value)>>>;

    /// Ada chats with nova, has just sent a message, and Telegram records what it is sent.
    async fn following() -> (tempfile::TempDir, Arc<FrontState>, Arc<Mutex<Hq>>, String, Sent, Next) {
        let (sent, next): (Sent, Next) = Default::default();
        let (s, n) = (sent.clone(), next.clone());
        let api = Router::new().route(
            "/bot123:TOKEN/sendMessage",
            post(move |Json(b): Json<Value>| async move {
                assert_eq!(b["chat_id"], "42");
                let mut n = n.lock().unwrap();
                let (code, body) = if n.is_empty() {
                    let mut s = s.lock().unwrap();
                    s.push(b["text"].as_str().unwrap().to_owned());
                    (200, json!({"ok": true, "result": {"message_id": 100 + s.len()}}))
                } else {
                    n.remove(0)
                };
                (StatusCode::from_u16(code).unwrap(), Json(body))
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, api).await });
        let dir = tempfile::tempdir().unwrap();
        let st = state_with_telegram(dir.path(), format!("http://{addr}")).await;
        let hq = hq(&st);
        let ada = seed(&st).await;
        write(&st, "/chat nova", None).await;
        assert_eq!(write(&st, "hi", None).await, None);
        (dir, st, hq, ada, sent, next)
    }

    fn msg(id: &str, role: &str, body: &str) -> Value {
        json!({"id": id, "role": role, "body": body, "created_ms": 1})
    }

    #[tokio::test]
    async fn answers_arrive_once_and_can_be_replied_to() {
        let (_d, st, hq, _ada, sent, _) = following().await;
        let (http, mut f) = (poll_client(), HashMap::new());
        hq.lock().unwrap().chat = json!({"live": true, "messages": [
            msg("1", "user", "hi"), msg("2", "agent", "Hello"), msg("3", "user", "And?"), msg("4", "agent", "Done")]});
        for _ in 0..4 {
            relay_once(&st, &http, &mut f).await;
        }
        assert_eq!(sent.lock().unwrap().clone(), ["nova: Hello", "nova: Done"]);
        // Also after a restart, which forgets what is in memory.
        relay_once(&st, &http, &mut HashMap::new()).await;
        assert_eq!(sent.lock().unwrap().len(), 2);
        hq.lock().unwrap().posts.clear();
        assert_eq!(write(&st, "thanks", Some(102)).await, None);
        assert_eq!(hq.lock().unwrap().posts[0].0, "/chats/hq1/messages");
    }

    #[tokio::test]
    async fn trouble_with_telegram_neither_loses_nor_repeats_a_part() {
        let (_d, st, hq, _ada, sent, next) = following().await;
        let (http, mut f) = (poll_client(), HashMap::new());
        let long = format!("{}\n{}", "a".repeat(3000), "b".repeat(3000));
        hq.lock().unwrap().chat = json!({"live": true, "messages": [msg("1", "agent", &long), msg("2", "agent", "bad"), msg("3", "agent", "last")]});
        relay_once(&st, &http, &mut f).await;
        assert_eq!(sent.lock().unwrap().len(), 1, "one part a round");
        next.lock()
            .unwrap()
            .push((429, json!({"parameters": {"retry_after": 30}})));
        relay_once(&st, &http, &mut f).await;
        let again = f["hq1"].again.unwrap();
        assert!(
            again > Instant::now() + Duration::from_secs(25),
            "Telegram's pause is kept"
        );
        relay_once(&st, &http, &mut f).await;
        assert_eq!(sent.lock().unwrap().len(), 1, "nothing is sent during the pause");
        f.get_mut("hq1").unwrap().again = None;
        relay_once(&st, &http, &mut f).await;
        assert_eq!(sent.lock().unwrap().concat(), format!("nova: {long}"));
        assert_eq!(f["hq1"].pause, 0);
        // One Telegram refuses for good is skipped.
        next.lock().unwrap().push((400, json!({"description": "bad"})));
        relay_once(&st, &http, &mut f).await;
        relay_once(&st, &http, &mut f).await;
        assert_eq!(sent.lock().unwrap().last().unwrap(), "nova: last");
    }

    #[tokio::test]
    async fn an_ended_process_ends_following() {
        let (_d, st, hq, ada, sent, _) = following().await;
        let (http, mut f) = (poll_client(), HashMap::new());
        let gone = json!({"live": false, "messages": [msg("1", "user", "hi")]});
        hq.lock().unwrap().chat = gone.clone();
        relay_once(&st, &http, &mut f).await;
        assert!(
            sent.lock().unwrap().is_empty(),
            "it may still be starting, or finishing its answer"
        );
        // A newer message starts the wait afresh, and is not stopped by the older one's end.
        let old = open(&st, &ada).await.unwrap();
        tokio::time::sleep(GRACE).await;
        assert_eq!(write(&st, "hello?", None).await, None);
        follow(&st, &old, 0, old.follow_ms).await.unwrap();
        relay_once(&st, &http, &mut f).await;
        assert!(sent.lock().unwrap().is_empty());
        assert!(open(&st, &ada).await.unwrap().follow_ms > old.follow_ms);

        tokio::time::sleep(GRACE).await;
        for _ in 0..2 {
            relay_once(&st, &http, &mut f).await;
        }
        let said = sent.lock().unwrap().clone();
        assert!(
            said.len() == 1 && said[0].starts_with("nova stopped without answering."),
            "{said:?}"
        );
        assert_eq!(
            open(&st, &ada).await.unwrap().follow_ms,
            0,
            "the chat itself stays open"
        );

        // Having answered, it ends silently.
        assert_eq!(write(&st, "again", None).await, None);
        hq.lock().unwrap().chat =
            json!({"live": false, "messages": [msg("1", "user", "hi"), msg("2", "agent", "yes")]});
        relay_once(&st, &http, &mut f).await;
        relay_once(&st, &http, &mut f).await;
        tokio::time::sleep(GRACE).await;
        relay_once(&st, &http, &mut f).await;
        assert_eq!(sent.lock().unwrap()[1..], ["nova: yes"]);
        assert_eq!(open(&st, &ada).await.unwrap().follow_ms, 0);
    }

    #[tokio::test]
    async fn nothing_is_passed_on_without_access() {
        let answer = json!({"live": true, "messages": [msg("1", "agent", "secret")]});
        for how in ["stopped", "unlinked", "disabled", "someone else's", "refused"] {
            let (_d, st, hq, ada, sent, _) = following().await;
            hq.lock().unwrap().chat = answer.clone();
            let uid = ada.clone();
            match how {
                "stopped" => {
                    write(&st, "/stop", None).await;
                }
                "refused" => hq.lock().unwrap().chat = json!({"status": 403}),
                _ => {
                    crate::front::add_user(&st.cfg, "bob", "bob@example.org", "Bob", crate::front::tests::PW, false)
                        .unwrap();
                    let bob = user_id(&st, "bob").await;
                    st.db
                        .call(move |c| {
                            match how {
                                "unlinked" => unlink(c, &uid, "t")?,
                                "disabled" => c.execute("UPDATE users SET disabled=1 WHERE id=?1", [&uid])?,
                                _ => c.execute("UPDATE user_channels SET user_id=?1", [&bob])?,
                            };
                            Ok(())
                        })
                        .await
                        .unwrap();
                }
            }
            relay_once(&st, &poll_client(), &mut HashMap::new()).await;
            assert!(sent.lock().unwrap().is_empty(), "{how}");
            let left = open(&st, &ada).await.map_or(0, |o| o.follow_ms);
            assert_eq!(left, 0, "{how}: no longer followed");
        }
    }

    #[tokio::test]
    async fn what_happens_during_the_read_counts() {
        for sql in [
            "DELETE FROM telegram_chats",
            "UPDATE telegram_chats SET hq_chat='hq2'",
            "UPDATE telegram_chats SET follow_ms=follow_ms+1",
        ] {
            let (_d, st, hq, _ada, sent, _) = following().await;
            {
                let mut h = hq.lock().unwrap();
                h.chat = json!({"live": true, "messages": [msg("1", "agent", "late")]});
                h.during_read = sql;
            }
            relay_once(&st, &poll_client(), &mut HashMap::new()).await;
            assert!(sent.lock().unwrap().is_empty(), "{sql}");
        }
    }

    #[tokio::test]
    async fn a_panic_pauses_the_chat_and_the_loop_goes_on() {
        let (_d, st, hq, _ada, sent, _) = following().await;
        hq.lock().unwrap().chat = json!({"live": true, "messages": [msg("1", "agent", "panic-test")]});
        let mut f = HashMap::new();
        relay_once(&st, &poll_client(), &mut f).await;
        assert!(f["hq1"].again.unwrap() > Instant::now() + Duration::from_secs(50));
        assert!(sent.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn trouble_with_the_worker_pauses_only_that_chat() {
        let (_d, st, hq, ada, sent, _) = following().await;
        hq.lock().unwrap().chat = json!({"status": 500});
        let mut f = HashMap::new();
        relay_once(&st, &poll_client(), &mut f).await;
        assert!(f["hq1"].again.is_some() && f["hq1"].pause == 2);
        assert!(open(&st, &ada).await.unwrap().follow_ms > 0, "still followed");
        f.get_mut("hq1").unwrap().again = None;
        hq.lock().unwrap().chat = json!({"live": true, "messages": [msg("1", "agent", "back")]});
        relay_once(&st, &poll_client(), &mut f).await;
        assert_eq!(sent.lock().unwrap().clone(), ["nova: back"]);
    }

    #[test]
    fn long_answers_are_split_within_the_limit() {
        for text in [
            String::new(),
            "short".into(),
            "ä€😀".repeat(2000),
            format!("{}\n{}", "x".repeat(3000), "y".repeat(3000)),
            format!("\n{}", "z".repeat(9000)),
        ] {
            let p = parts(&text);
            assert_eq!(p.concat(), text);
            assert!(p.iter().all(|p| p.len() <= PART && (!p.is_empty() || text.is_empty())));
        }
        let text = format!("{}\n{}", "x".repeat(3000), "y".repeat(3000));
        assert!(parts(&text)[0].ends_with("x\n"), "split at the line break");
    }
}
