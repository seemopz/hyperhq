//! Live chat with one agent (spec §6.8): one CLI process per chat with stdin open
//! (`--input-format stream-json`), a slot from the chat pool, closed after a quiet spell; the next
//! message starts a fresh process whose briefing is the chat history.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::scheduler::Scheduler;
use super::store::{self, Finish};
use crate::adapter::RunSpec;
use crate::db::{new_id, now_ms};
use crate::run::outcome::{RunReport, StopReason, decide};
use crate::run::supervisor::{Timeouts, supervise_with_input};
use crate::stream::StreamEvent;

/// History lines carried into a fresh process.
const HISTORY: usize = 30;

pub struct ChatSession {
    input: mpsc::Sender<Vec<u8>>,
    last: Arc<std::sync::Mutex<Instant>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Chat {
    pub id: String,
    pub agent_id: String,
    pub created_by: String,
    pub title: String,
    pub task_id: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub id: String,
    pub role: String,
    pub author_id: Option<String>,
    pub body: String,
    pub created_ms: i64,
}

#[derive(Debug)]
pub enum ChatError {
    Busy,
    NotFound,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for ChatError {
    fn from(e: anyhow::Error) -> Self {
        ChatError::Other(e)
    }
}

pub fn create(c: &Connection, agent_id: &str, user: &str) -> anyhow::Result<Chat> {
    anyhow::ensure!(store::get_agent(c, agent_id)?.is_some(), "unknown agent");
    let now = now_ms();
    let id = new_id();
    c.execute(
        "INSERT INTO chats(id, agent_id, created_by, created_ms, updated_ms) VALUES(?1, ?2, ?3, ?4, ?4)",
        params![id, agent_id, user, now],
    )?;
    Ok(get(c, &id)?.expect("just created"))
}

pub fn get(c: &Connection, id: &str) -> anyhow::Result<Option<Chat>> {
    Ok(c.query_row(
        "SELECT id, agent_id, created_by, title, task_id, created_ms, updated_ms FROM chats WHERE id=?1",
        [id],
        |r| {
            Ok(Chat {
                id: r.get(0)?,
                agent_id: r.get(1)?,
                created_by: r.get(2)?,
                title: r.get(3)?,
                task_id: r.get(4)?,
                created_ms: r.get(5)?,
                updated_ms: r.get(6)?,
            })
        },
    )
    .optional()?)
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Chat>> {
    let ids: Vec<String> = c
        .prepare("SELECT id FROM chats ORDER BY updated_ms DESC LIMIT 100")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(ids.iter().filter_map(|i| get(c, i).ok().flatten()).collect())
}

pub fn messages(c: &Connection, chat: &str) -> anyhow::Result<Vec<Message>> {
    let mut q = c.prepare(
        "SELECT id, role, author_id, body, created_ms FROM chat_messages WHERE chat_id=?1 ORDER BY created_ms, id",
    )?;
    Ok(q.query_map([chat], |r| {
        Ok(Message {
            id: r.get(0)?,
            role: r.get(1)?,
            author_id: r.get(2)?,
            body: r.get(3)?,
            created_ms: r.get(4)?,
        })
    })?
    .collect::<Result<_, _>>()?)
}

fn add_message(c: &Connection, chat: &str, role: &str, author: Option<&str>, body: &str) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO chat_messages(id, chat_id, role, author_id, body, created_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![new_id(), chat, role, author, body, now_ms()],
    )?;
    c.execute("UPDATE chats SET updated_ms=?2 WHERE id=?1", params![chat, now_ms()])?;
    if role == "user" {
        c.execute(
            "UPDATE chats SET title=substr(?2, 1, 80) WHERE id=?1 AND title=''",
            params![chat, body],
        )?;
    }
    Ok(())
}

fn user_line(text: &str) -> Vec<u8> {
    let mut v = json!({"type": "user", "message": {"role": "user", "content": text}})
        .to_string()
        .into_bytes();
    v.push(b'\n');
    v
}

impl Scheduler {
    pub async fn chat_is_live(&self, chat: &str) -> bool {
        self.chats.lock().await.contains_key(chat)
    }

    /// Posts a person's message: to the live process, or by starting one with the history.
    pub async fn chat_send(self: &Arc<Self>, chat_id: &str, user: &str, text: &str) -> Result<(), ChatError> {
        let (cid, u, t) = (chat_id.to_owned(), user.to_owned(), text.to_owned());
        let chat = self
            .db()
            .call(move |c| {
                let Some(chat) = get(c, &cid)? else { return Ok(None) };
                add_message(c, &cid, "user", Some(&u), &t)?;
                Ok(Some(chat))
            })
            .await?
            .ok_or(ChatError::NotFound)?;
        let mut sessions = self.chats.lock().await;
        if let Some(s) = sessions.get(chat_id) {
            *s.last.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
            if s.input.send(user_line(text)).await.is_ok() {
                return Ok(());
            }
            sessions.remove(chat_id);
        }
        if sessions.len() >= self.cfg.limits.chat_pool as usize {
            return Err(ChatError::Busy);
        }
        let session = self.start_chat(&chat).await?;
        sessions.insert(chat_id.to_owned(), session);
        Ok(())
    }

    /// Ends a live chat: its stdin closes and the CLI finishes.
    pub async fn chat_close(&self, chat_id: &str) -> bool {
        self.chats.lock().await.remove(chat_id).is_some()
    }

    async fn start_chat(self: &Arc<Self>, chat: &Chat) -> anyhow::Result<ChatSession> {
        let (cid, aid) = (chat.id.clone(), chat.agent_id.clone());
        let (agent, history, run_id) = self
            .db()
            .call(move |c| {
                let agent = store::get_agent(c, &aid)?.ok_or_else(|| anyhow::anyhow!("agent gone"))?;
                let history = messages(c, &cid)?;
                let run_id = new_id();
                c.execute(
                    "INSERT INTO runs(id, agent_id, task_id, kind, trigger, status, attempt, not_before_ms, started_ms, created_ms, chat_id)
                     VALUES(?1, ?2, NULL, 'chat', 'chat', 'running', 1, 0, ?3, ?3, ?4)",
                    params![run_id, aid, now_ms(), cid],
                )?;
                Ok((agent, history, run_id))
            })
            .await?;
        // The first line carries the history (spec §6.8: the next message after a close starts a
        // fresh run with the chat history as its briefing).
        let start = history.len().saturating_sub(HISTORY);
        let mut first = String::new();
        if history.len() > 1 {
            first.push_str("Conversation so far:\n");
            for m in &history[start..history.len() - 1] {
                first.push_str(&format!("{}: {}\n", m.role, m.body));
            }
            first.push_str("\nNew message:\n");
        }
        first.push_str(&history.last().map(|m| m.body.clone()).unwrap_or_default());

        let dir = self.layout().company_dir.join("chats").join(&chat.id);
        tokio::fs::create_dir_all(&dir).await?;
        let private = self.run_private_dir(&run_id);
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&private)?;
        }
        let prompt_file = private.join("prompt.md");
        tokio::fs::write(&prompt_file, &agent.prompt).await?;
        let spec = RunSpec {
            run_id: run_id.clone(),
            workdir: dir,
            briefing: user_line(&first),
            model: agent.model.clone(),
            effort: agent.effort.clone(),
            prompt_file,
            env: self.cfg.env.clone(),
            // shortcut: chats have no GuildHQ tools (no task to scope a run token to); turn the
            // chat into a task for that.
            mcp_config: None,
            settings_file: None,
            chat: true,
            resume: None,
            sandbox: None,
        };
        let (tx, rx) = mpsc::channel::<Vec<u8>>(16);
        let last = Arc::new(std::sync::Mutex::new(Instant::now()));
        let (stop_tx, stop_rx) = watch::channel(None);
        let this = self.clone();
        let (cid, rid, last2) = (chat.id.clone(), run_id.clone(), last.clone());
        tokio::spawn(async move {
            let db = this.db().clone();
            let (cid2, rid2) = (cid.clone(), rid.clone());
            let report = supervise_with_input(
                this.adapter.as_ref(),
                &spec,
                Timeouts {
                    silence: None,
                    max_run: None,
                    sigint_grace: this.cfg.sigint_grace,
                    sigterm_grace: this.cfg.sigterm_grace,
                },
                stop_rx,
                Some(rx),
                |_| {},
                move |seq, line, ev| {
                    *last2.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
                    let (db, cid, rid, line) = (
                        db.clone(),
                        cid2.clone(),
                        rid2.clone(),
                        String::from_utf8_lossy(line).into_owned(),
                    );
                    let reply = match ev {
                        StreamEvent::Result(r) => r.text.clone().filter(|t| !t.trim().is_empty()),
                        _ => None,
                    };
                    tokio::spawn(async move {
                        let _ = db
                            .call(move |c| {
                                store::insert_event(c, &rid, seq, now_ms(), &line)?;
                                if let Some(text) = reply {
                                    add_message(c, &cid, "agent", None, &text)?;
                                }
                                Ok(())
                            })
                            .await;
                    });
                },
            )
            .await;
            this.chats.lock().await.remove(&cid);
            let _ = tokio::fs::remove_dir_all(this.run_private_dir(&rid)).await;
            let report = report.unwrap_or_else(|e| RunReport {
                stderr_tail: format!("{e:#}"),
                ..Default::default()
            });
            let outcome = decide(&report);
            let _ = this
                .db()
                .call(move |c| {
                    let f = Finish {
                        outcome: outcome.as_str(),
                        detail: None,
                        exit_code: report.exit_code,
                        signal: report.signal,
                        usage: report.result.as_ref().and_then(|r| r.usage.as_ref()),
                        report: None,
                    };
                    store::finish_run(c, &rid, &f)?;
                    if let Some(r) = &report.result {
                        c.execute(
                            "UPDATE runs SET tokens=?2, cost_usd=?3, model=?4 WHERE id=?1",
                            params![rid, r.budget_tokens(), r.total_cost_usd, r.main_model()],
                        )?;
                    }
                    Ok(())
                })
                .await;
        });
        // Closes the chat after a quiet spell; SIGINT if the CLI does not finish by itself.
        let (this, cid, idle, last3) = (self.clone(), chat.id.clone(), self.cfg.chat_idle, last.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(idle.min(Duration::from_secs(30)).max(Duration::from_millis(50))).await;
                let quiet = last3.lock().unwrap_or_else(|p| p.into_inner()).elapsed();
                if quiet < idle {
                    if !this.chat_is_live(&cid).await {
                        return;
                    }
                    continue;
                }
                this.chat_close(&cid).await;
                tokio::time::sleep(Duration::from_secs(30).min(idle * 2)).await;
                let _ = stop_tx.send(Some(StopReason::User));
                return;
            }
        });
        Ok(ChatSession { input: tx, last })
    }
}

/// The chat as a task for its agent: title from the first message, the transcript as description.
pub fn to_task_fields(chat: &Chat, msgs: &[Message]) -> store::NewTask {
    let first = msgs
        .iter()
        .find(|m| m.role == "user")
        .map(|m| m.body.as_str())
        .unwrap_or("Chat");
    let title: String = first.chars().take(80).collect();
    let transcript: String = msgs.iter().map(|m| format!("{}: {}\n\n", m.role, m.body)).collect();
    store::NewTask {
        title,
        description: format!("From a chat:\n\n{transcript}"),
        assignee_agent_id: Some(chat.agent_id.clone()),
        ..Default::default()
    }
}
