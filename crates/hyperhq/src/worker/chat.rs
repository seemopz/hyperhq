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
use crate::run::outcome::{Outcome, RunReport, StopReason, decide};
use crate::run::supervisor::{Timeouts, supervise_process};
use crate::stream::StreamEvent;

/// History lines carried into a fresh process.
const HISTORY: usize = 30;

pub struct ChatSession {
    /// The run of this process; a finishing process only removes its own session.
    run_id: String,
    input: mpsc::Sender<Vec<u8>>,
    last: Arc<std::sync::Mutex<Instant>>,
    stop: Arc<watch::Sender<Option<StopReason>>>,
}

impl ChatSession {
    pub(super) fn is_run(&self, run_id: &str) -> bool {
        self.run_id == run_id
    }

    pub(super) fn stop(&self, why: StopReason) -> bool {
        self.stop.send(Some(why)).is_ok()
    }

    /// A session whose process is gone (nothing reads its input).
    #[cfg(test)]
    pub(super) fn dead(run_id: &str) -> Self {
        let (input, _) = mpsc::channel(1);
        Self {
            run_id: run_id.into(),
            input,
            last: Arc::new(std::sync::Mutex::new(Instant::now())),
            stop: Arc::new(watch::channel(None).0),
        }
    }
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

/// A step on the way to an answer (`stream::Step`): `kind` is `text` or `tool`.
#[derive(Debug, Clone, Serialize)]
pub struct Step {
    pub id: String,
    pub run_id: String,
    pub kind: String,
    pub body: String,
    pub created_ms: i64,
}

/// Steps shown per chat: the newest ones.
const STEPS_SHOWN: i64 = 1000;

#[derive(Debug)]
pub enum ChatError {
    Busy,
    NotFound,
    /// The agent is paused or a budget is used up (the reason).
    Refused(String),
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

/// The chat's newest steps, oldest first.
pub fn steps(c: &Connection, chat: &str) -> anyhow::Result<Vec<Step>> {
    let mut q = c.prepare(
        "SELECT id, run_id, kind, body, created_ms FROM (
           SELECT * FROM chat_steps WHERE chat_id=?1 ORDER BY created_ms DESC, seq DESC, part DESC LIMIT ?2)
         ORDER BY created_ms, seq, part",
    )?;
    Ok(q.query_map(params![chat, STEPS_SHOWN], |r| {
        Ok(Step {
            id: r.get(0)?,
            run_id: r.get(1)?,
            kind: r.get(2)?,
            body: r.get(3)?,
            created_ms: r.get(4)?,
        })
    })?
    .collect::<Result<_, _>>()?)
}

/// Stores the steps of one stream line (`seq`) of run `run`, seen at `at`.
fn add_steps(
    c: &Connection,
    chat: &str,
    run: &str,
    seq: u64,
    at: i64,
    steps: &[crate::stream::Step],
) -> anyhow::Result<()> {
    use crate::stream::Step::{Text, Tool};
    for (part, s) in steps.iter().enumerate() {
        let (kind, body) = match s {
            Text(t) => ("text", t),
            Tool(t) => ("tool", t),
        };
        c.execute(
            "INSERT INTO chat_steps(id, chat_id, run_id, seq, part, kind, body, created_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![new_id(), chat, run, seq as i64, part as i64, kind, body, at],
        )?;
    }
    Ok(())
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

/// The first message of a fresh process: who the agent is (`me`), the latest history (newest
/// kept first, within the briefing cap) and the new message.
fn history_briefing(me: &str, history: &[Message]) -> String {
    let Some((new, before)) = history.split_last() else {
        return me.to_string();
    };
    let mut budget = crate::run::briefing::BRIEFING_CAP.saturating_sub(me.len() + new.body.len());
    let mut lines: Vec<String> = Vec::new();
    for m in before.iter().rev().take(HISTORY) {
        let line = format!("{}: {}\n", m.role, m.body);
        if line.len() > budget {
            break;
        }
        budget -= line.len();
        lines.push(line);
    }
    if lines.is_empty() {
        return format!("{me}{}", new.body);
    }
    lines.reverse();
    format!(
        "{me}Conversation so far:\n{}\nNew message:\n{}",
        lines.concat(),
        new.body
    )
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

    /// Removes the working folders of chats quiet for more than `days` (their history is in the
    /// database; a later message starts in a fresh folder). Returns how many went.
    pub async fn clean_chat_folders(&self, days: u32) -> usize {
        let cutoff = now_ms() - i64::from(days) * 86_400_000;
        let quiet: Vec<String> = self
            .db()
            .call(move |c| {
                let mut q = c.prepare("SELECT id FROM chats WHERE updated_ms < ?1")?;
                Ok(q.query_map([cutoff], |r| r.get::<_, String>(0))?
                    .collect::<Result<_, _>>()?)
            })
            .await
            .unwrap_or_default();
        let root = self.layout().company_dir.join("chats");
        let mut n = 0;
        for id in quiet {
            let dir = root.join(&id);
            // Held while removing: a chat starting meanwhile waits and then makes a fresh folder.
            let live = self.chats.lock().await;
            if dir.exists() && !live.contains_key(&id) && tokio::fs::remove_dir_all(&dir).await.is_ok() {
                n += 1;
            }
            drop(live);
        }
        n
    }

    /// Posts a person's message: to the live process, or by starting one with the history.
    pub async fn chat_send(self: &Arc<Self>, chat_id: &str, user: &str, text: &str) -> Result<(), ChatError> {
        // A task of its own: a caller that hangs up must not stop a start halfway, which would
        // keep its chat slot and its host or runner until the worker restarts.
        let (this, chat_id, user, text) = (self.clone(), chat_id.to_owned(), user.to_owned(), text.to_owned());
        tokio::spawn(async move { this.send_or_start(&chat_id, &user, &text).await })
            .await
            .map_err(anyhow::Error::from)?
    }

    async fn send_or_start(self: &Arc<Self>, chat_id: &str, user: &str, text: &str) -> Result<(), ChatError> {
        if self.stopping() {
            return Err(ChatError::Refused(
                "HyperHQ is restarting; try again in a minute".into(),
            ));
        }
        // No new chat without a free Claude credential for the agent's department.
        if !self.chat_is_live(chat_id).await {
            let cid = chat_id.to_owned();
            let dept: Option<String> = self
                .db()
                .call(move |c| {
                    Ok(rusqlite::OptionalExtension::optional(c.query_row(
                        "SELECT a.department_id FROM chats ch JOIN agents a ON a.id=ch.agent_id WHERE ch.id=?1",
                        [&cid],
                        |r| r.get(0),
                    ))?)
                })
                .await?;
            if !self.credential_free(dept.clone()).await? {
                let free_at = self
                    .db()
                    .call(move |c| super::credentials::next_free_ms(c, dept.as_deref(), now_ms()))
                    .await?;
                let paused = free_at.map_or(0, |t| t - now_ms());
                return Err(ChatError::Refused(if paused > 0 {
                    format!(
                        "no Claude credential is free: the first is rate-limited or refused for about {} more minutes; try again then",
                        paused / 60_000 + 1
                    )
                } else {
                    "no Claude credential is free (API credit used up or rate-limited); an admin checks Admin → Claude access (or on the department's page)".into()
                }));
            }
        }
        // Held from the count to the start: two chats starting at once must not both see a free slot.
        let mut sessions = self.chats.lock().await;
        let cid = chat_id.to_owned();
        let (chat, refused, running) = self
            .db()
            .call(move |c| {
                let Some(chat) = get(c, &cid)? else { return Ok(None) };
                // The same gates as task runs: a paused agent or a used-up budget takes no work.
                let refused = match store::get_agent(c, &chat.agent_id)? {
                    Some(a) if a.paused => Some(format!("agent {} is paused", a.name)),
                    _ => super::usage::exhausted(c, &chat.agent_id, None, now_ms())?,
                };
                // Closed chats whose process has not ended yet still hold their slot.
                let running: i64 = c.query_row(
                    "SELECT COUNT(*) FROM runs WHERE kind='chat' AND status='running'",
                    [],
                    |r| r.get(0),
                )?;
                Ok(Some((chat, refused, running as usize)))
            })
            .await?
            .ok_or(ChatError::NotFound)?;
        if let Some(why) = refused {
            return Err(ChatError::Refused(why));
        }
        let stored = if let Some(s) = sessions.get(chat_id) {
            *s.last.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
            self.store_user_message(chat_id, user, text).await?;
            if s.input.send(user_line(text)).await.is_ok() {
                return Ok(());
            }
            sessions.remove(chat_id);
            true
        } else {
            if running.max(sessions.len()) >= self.cfg.limits.chat_pool as usize {
                return Err(ChatError::Busy);
            }
            false
        };
        // An agent on a remote runner (`run_on`) chats there, while one is usable; one tied to
        // remote hosts only while one per label is usable (`hosts`). The claim itself is the
        // check: a task run taking the last slot meanwhile means a refusal.
        let run_id = new_id();
        let aid = chat.agent_id.clone();
        let (label, runners) = self
            .db()
            .call(move |c| {
                let label = super::agents::doc_of(c, &aid)?.and_then(|d| d.front.run_on);
                let runners = if label.is_some() {
                    super::runners::list(c)?
                } else {
                    Vec::new()
                };
                Ok((label, runners))
            })
            .await?;
        // Before the runner claim: an error here must not leave the claim behind.
        let (labels, hosts) = self.host_wants(&chat.agent_id).await?;
        if let Some(label) = &label {
            let (now, allow, pinned) = (now_ms(), self.cfg.allow_unsandboxed_runners, self.adapter.version());
            if self
                .runners
                .claim(&run_id, &runners, Some(label), None, &|r| {
                    super::runners::usable(r, now, allow, pinned.as_deref()).is_ok()
                })
                .is_none()
            {
                let why = runners
                    .iter()
                    .filter(|r| r.has_label(label))
                    .find_map(|r| super::runners::usable(r, now, allow, pinned.as_deref()).err())
                    .unwrap_or_else(|| format!("runner {label} is busy or not set up"));
                return Err(ChatError::Refused(format!("{why}; try again later")));
            }
        }
        if label.is_none() && !labels.is_empty() && self.hosts_board().claim(&run_id, &hosts, &labels, &[]).is_none() {
            let missing = self.hosts_board().missing(&hosts, &labels, &[]);
            return Err(ChatError::Refused(format!(
                "host {} is offline, paused or busy; try again later",
                if missing.is_empty() { &labels } else { &missing }.join(", ")
            )));
        }
        let started = async {
            if !stored {
                self.store_user_message(chat_id, user, text).await?;
            }
            self.start_chat(&chat, &run_id).await
        };
        match started.await {
            Ok(session) => {
                sessions.insert(chat_id.to_owned(), session);
                Ok(())
            }
            Err(e) => {
                self.hosts_board().release(&run_id);
                self.runners.forget(&run_id);
                Err(e.into())
            }
        }
    }

    async fn store_user_message(&self, chat: &str, user: &str, text: &str) -> anyhow::Result<()> {
        let (cid, u, t) = (chat.to_owned(), user.to_owned(), text.to_owned());
        self.db()
            .call(move |c| add_message(c, &cid, "user", Some(&u), &t))
            .await
    }

    /// Ends a live chat: its stdin closes and the CLI finishes its answer; SIGINT if it has not
    /// ended after a grace period.
    pub async fn chat_close(&self, chat_id: &str) -> bool {
        let Some(s) = self.chats.lock().await.remove(chat_id) else {
            return false;
        };
        drop(s.input);
        let grace = Duration::from_secs(30).min(self.cfg.chat_idle * 2);
        tokio::spawn(async move {
            tokio::time::sleep(grace).await;
            let _ = s.stop.send(Some(StopReason::User));
        });
        true
    }

    /// Starts the chat's process as run `run_id`, which already holds the agent's remote hosts.
    async fn start_chat(self: &Arc<Self>, chat: &Chat, run_id: &str) -> anyhow::Result<ChatSession> {
        let (cid, aid, rid) = (chat.id.clone(), chat.agent_id.clone(), run_id.to_owned());
        let (agent, history, run_id, me) = self
            .db()
            .call(move |c| {
                let agent = store::get_agent(c, &aid)?.ok_or_else(|| anyhow::anyhow!("agent gone"))?;
                let history = messages(c, &cid)?;
                let dept: String = c.query_row(
                    "SELECT name FROM departments WHERE id=?1",
                    [&agent.department_id],
                    |r| r.get(0),
                )?;
                let me = crate::run::briefing::identity(&agent.name, agent.title.as_deref(), &dept);
                c.execute(
                    "INSERT INTO runs(id, agent_id, task_id, kind, trigger, status, attempt, not_before_ms, started_ms, created_ms, chat_id, department_id, effort)
                     VALUES(?1, ?2, NULL, 'chat', 'chat', 'running', 1, 0, ?3, ?3, ?4, ?5, ?6)",
                    params![rid, aid, now_ms(), cid, agent.department_id, agent.effort],
                )?;
                Ok((agent, history, rid, me))
            })
            .await?;
        // The first line carries the history (spec §6.8: the next message after a close starts a
        // fresh run with the chat history as its briefing).
        let first = history_briefing(&me, &history);

        let dir = self.layout().company_dir.join("chats").join(&chat.id);
        let remote = self.runners.runner_of(&run_id);
        // Everything that can fail between the run row and the process: any failure finishes the
        // run, so it never holds a chat slot as "running".
        let prepared = async {
            tokio::fs::create_dir_all(&dir).await?;
            let place = match &remote {
                Some(r) => {
                    let (rid, name) = (run_id.clone(), r.clone());
                    self.db()
                        .call(move |c| Ok(c.execute("UPDATE runs SET runner=?2 WHERE id=?1", params![rid, name])?))
                        .await?;
                    self.runner_place(r)
                        .await?
                        .dir(&dir, &format!("chats/{}", chat.id))
                        .dir(&self.run_private_dir(&run_id), &format!("runs/{run_id}"))
                        .dir(&self.agent_memory_dir(&agent.id), &format!("memory/{}", agent.id))
                }
                None => super::place::Place::local(),
            };
            let setup = self.process_setup(&run_id, &agent.id, &place, None).await?;
            let prompt_file = setup.private.join("prompt.md");
            let mac = if remote.is_some() {
                crate::run::briefing::MAC_NOTE
            } else {
                ""
            };
            tokio::fs::write(&prompt_file, format!("{}{}{mac}", agent.prompt, setup.prompt_note)).await?;
            // HyperHQ's tools as in every run (spec §8), limited to reading in a chat (see `mcp`).
            let mcp = self.write_mcp_config(&setup, &run_id, &agent.id, None, &place).await?;
            anyhow::Ok((setup, prompt_file, mcp, place))
        }
        .await;
        let (setup, prompt_file, (mcp_config, programs), place) = match prepared {
            Ok(p) => p,
            Err(e) => {
                let rid = run_id.clone();
                let detail = format!("{e:#}");
                let _ = self
                    .db()
                    .call(move |c| {
                        let f = Finish {
                            outcome: "error",
                            detail: Some(&detail),
                            exit_code: None,
                            signal: None,
                            usage: None,
                            report: None,
                        };
                        store::finish_run(c, &rid, &f)
                    })
                    .await;
                self.drop_private(&run_id).await;
                return Err(e);
            }
        };
        let mut spec = RunSpec {
            run_id: run_id.clone(),
            workdir: dir.clone(),
            briefing: user_line(&first),
            model: agent.model.clone(),
            effort: agent.effort.clone(),
            prompt_file,
            env: setup.env.clone(),
            mcp_config,
            settings_file: Some(setup.settings_file.clone()),
            chat: true,
            resume: None,
            sandbox: if remote.is_some() {
                None
            } else {
                self.sandbox_plan(&setup, &dir, &dir, Vec::new())
            },
            skills_dir: setup.skills_dir.clone(),
            permission_mode: setup.permission_mode,
        };
        self.mount_programs(&mut spec, &programs);
        let max_run = (agent.config.limits.max_run_min > 0).then(|| self.cfg.minute * agent.config.limits.max_run_min);
        let (tx, rx) = mpsc::channel::<Vec<u8>>(16);
        let last = Arc::new(std::sync::Mutex::new(Instant::now()));
        let (stop_tx, stop_rx) = watch::channel(None);
        let stop = Arc::new(stop_tx);
        let agent_id = agent.id.clone();
        let this = self.clone();
        let (cid, rid, last2) = (chat.id.clone(), run_id.clone(), last.clone());
        let credential = setup.credential.clone();
        // A failure here ends up in the run's report like any other: the run row gets finished.
        let process = match &remote {
            Some(r) => self
                .remote_job("chat", &spec, &place, &setup, &dir, serde_json::Value::Null)
                .await
                .map(|job| self.runners.start_remote(&run_id, r, job)),
            None => crate::run::supervisor::spawn_local(self.adapter.as_ref(), &spec),
        };
        if process.is_ok() {
            // The end of the setup, for `chat-timings`; on a runner, when the job was handed over.
            // Only a figure: a failure must not keep the started process from being supervised.
            let (rid, at) = (run_id.clone(), now_ms());
            if let Err(e) = self
                .db()
                .call(move |c| Ok(c.execute("UPDATE runs SET spawned_ms=?2 WHERE id=?1", params![rid, at])?))
                .await
            {
                tracing::warn!("noting when chat run {run_id} started failed: {e:#}");
            }
        }
        tokio::spawn(async move {
            let db = this.db().clone();
            let (cid2, rid2, this2) = (cid.clone(), rid.clone(), this.clone());
            let report = match process {
                Err(e) => Err(e),
                Ok(process) => {
                    supervise_process(
                        process,
                        spec.briefing.clone(),
                        Timeouts {
                            silence: None,
                            max_run,
                            sigint_grace: this.cfg.sigint_grace,
                            sigterm_grace: this.cfg.sigterm_grace,
                        },
                        stop_rx,
                        Some(rx),
                        |_| {},
                        move |seq, line, ev| {
                            *last2.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
                            this2.note_progress(&rid2, line, ev);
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
                            // What the agent does meanwhile, timed here: the writes below may land
                            // out of order.
                            let at = now_ms();
                            let steps = match ev {
                                StreamEvent::Assistant { .. } => crate::stream::steps(line.as_bytes()),
                                _ => Vec::new(),
                            };
                            tokio::spawn(async move {
                                let _ = db
                                    .call(move |c| {
                                        store::insert_event(c, &rid, seq, at, &line)?;
                                        if !steps.is_empty() {
                                            add_steps(c, &cid, &rid, seq, at, &steps)?;
                                        }
                                        if let Some(text) = reply {
                                            add_message(c, &cid, "agent", None, &text)?;
                                        }
                                        Ok(())
                                    })
                                    .await;
                            });
                        },
                        // A chat's permission prompts never wait (`approve`).
                        |_| {},
                    )
                    .await
                }
            };
            this.drop_progress(&rid);
            {
                let mut chats = this.chats.lock().await;
                if chats.get(&cid).is_some_and(|s| s.run_id == rid) {
                    chats.remove(&cid);
                }
            }
            this.drop_private(&rid).await;
            let report = report.unwrap_or_else(|e| RunReport {
                stderr_tail: format!("{e:#}"),
                ..Default::default()
            });
            // A chat that answered before hitting the limit still hit it: that is how it ended.
            let outcome = if report.rate_limit.is_some() {
                if let Err(e) = this.note_rate_limit(&report, &credential).await {
                    tracing::error!("recording the chat's rate limit failed: {e:#}");
                }
                Outcome::RateLimited
            } else {
                decide(&report)
            };
            let aid = agent_id.clone();
            let _ = this
                .db()
                .call(move |c| {
                    if outcome == Outcome::CreditExhausted {
                        super::scheduler::credit_exhausted(c, &rid, &credential)?;
                    }
                    if outcome == Outcome::AuthFailure {
                        super::credentials::refused_again(c, &credential, now_ms())?;
                    }
                    let f = Finish {
                        outcome: outcome.as_str(),
                        detail: None,
                        exit_code: report.exit_code,
                        signal: report.signal,
                        usage: report.result.as_ref().and_then(|r| r.usage.as_ref()),
                        report: None,
                    };
                    store::finish_run(c, &rid, &f)?;
                    let r = report.result.as_ref();
                    c.execute(
                        "UPDATE runs SET tokens=?2, cost_usd=?3, model=?4 WHERE id=?1",
                        params![
                            rid,
                            report.charged_tokens(),
                            r.and_then(|r| r.total_cost_usd),
                            r.and_then(|r| r.main_model())
                        ],
                    )?;
                    super::usage::warn_if_close(c, &aid, None, now_ms())
                })
                .await;
        });
        // Closes the chat after a quiet spell (`chat_close` sends SIGINT if the CLI lingers).
        let (this, cid, rid, idle, last3) = (
            self.clone(),
            chat.id.clone(),
            run_id.clone(),
            match agent.config.limits.chat_idle_min {
                0 => self.cfg.chat_idle,
                n => self.cfg.minute * n,
            },
            last.clone(),
        );
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(idle.min(Duration::from_secs(30)).max(Duration::from_millis(50))).await;
                let quiet = last3.lock().unwrap_or_else(|p| p.into_inner()).elapsed();
                let mine = this.chats.lock().await.get(&cid).is_some_and(|s| s.run_id == rid);
                if !mine {
                    return;
                }
                if quiet >= idle {
                    this.chat_close(&cid).await;
                    return;
                }
            }
        });
        Ok(ChatSession {
            run_id,
            input: tx,
            last,
            stop,
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(role: &str, body: &str) -> Message {
        Message {
            id: String::new(),
            role: role.into(),
            author_id: None,
            body: body.into(),
            created_ms: 0,
        }
    }

    #[test]
    fn history_briefing_keeps_the_newest_within_the_cap() {
        let mut h = vec![msg("user", &"x".repeat(40_000)), msg("agent", "recent answer")];
        h.push(msg("user", "new question"));
        let me = crate::run::briefing::identity("dev", Some("Engineer"), "General");
        let b = history_briefing(&me, &h);
        assert!(b.len() <= crate::run::briefing::BRIEFING_CAP, "{}", b.len());
        assert!(b.starts_with("You are @dev (Engineer, department General).\n\nConversation so far:\n"));
        assert!(b.contains("agent: recent answer"));
        assert!(b.ends_with("New message:\nnew question"));
        assert_eq!(history_briefing(&me, &[msg("user", "only")]), format!("{me}only"));
    }
}
