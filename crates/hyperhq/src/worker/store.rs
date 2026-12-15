//! SQL for the company database. Plain functions on a connection, called inside `Db::call`.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::agents;
use super::audit::{self, Who};
use crate::db::{new_id, now_ms};
use crate::run::retry::RetryPolicy;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AskHuman {
    Block,
    /// The default: an agent that waits for every answer gets little done on its own.
    #[default]
    Assume,
}

/// How much an agent does without a person. Ordered from strictest to loosest: `grants_beyond`
/// relies on it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Manual,
    #[default]
    Auto,
    Bypass,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct AgentLimits {
    /// `0` = off.
    pub silence_timeout_min: u32,
    /// `0` = off.
    pub max_run_min: u32,
    /// A live chat closes after this many quiet minutes (spec §6.8); `0` = the default, 10.
    pub chat_idle_min: u32,
}

impl Default for AgentLimits {
    fn default() -> Self {
        AgentLimits {
            silence_timeout_min: 10,
            max_run_min: 60,
            chat_idle_min: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields, default)]
pub struct AgentConfig {
    pub limits: AgentLimits,
    pub retry: RetryPolicy,
    pub ask_human: AskHuman,
    pub permission_mode: PermissionMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub model: String,
    pub effort: String,
    pub prompt: String,
    pub config: AgentConfig,
    pub created_ms: i64,
    pub description: String,
    pub title: Option<String>,
    pub role: Option<String>,
    pub reports_to: Option<String>,
    /// A paused agent keeps its queue but starts no runs.
    pub paused: bool,
    /// A personal agent's person: only they (and admins) give it work or chat with it.
    pub owner_user_id: Option<String>,
    /// The template it was made from, `<source>@<commit>:<path>`.
    pub template: Option<String>,
    pub department_id: String,
    /// Seed of the pixel avatar from the AGENT.md frontmatter; the UI falls back to the name.
    pub avatar: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub description: String,
    pub status: String,
    pub assignee_agent_id: Option<String>,
    /// A person as the assignee (spec §4: people are workers too). Exclusive with the agent.
    pub assignee_user_id: Option<String>,
    /// Waiting for a person's approval before the assignee sees it.
    pub held: bool,
    pub project_id: Option<String>,
    pub goal_id: Option<String>,
    pub parent_task_id: Option<String>,
    pub labels: Vec<String>,
    pub priority: String,
    pub due_ms: Option<i64>,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub department_id: String,
    /// Waits in its department's inbox for someone to assign it (org model spec §4).
    pub triage: bool,
}

/// Fields of a new task; everything but the title is optional.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTask {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub assignee_agent_id: Option<String>,
    pub assignee_user_id: Option<String>,
    pub project_id: Option<String>,
    /// Defaults to the project's department, else the oldest one (callers pass the creator's).
    pub department_id: Option<String>,
    pub goal_id: Option<String>,
    pub parent_task_id: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    pub priority: Option<String>,
    pub due_ms: Option<i64>,
    /// Tasks that must be done before this one starts.
    #[serde(default)]
    pub depends_on: Vec<String>,
}

pub const PRIORITIES: &[&str] = &["low", "normal", "high", "urgent"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    pub task_id: String,
    pub author_kind: String,
    pub author_id: Option<String>,
    pub body: String,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub agent_id: String,
    pub task_id: Option<String>,
    pub kind: String,
    pub trigger: String,
    pub status: String,
    pub attempt: i64,
    pub not_before_ms: i64,
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    pub pid: Option<i64>,
    pub exit_code: Option<i64>,
    pub signal: Option<i64>,
    pub outcome: Option<String>,
    pub outcome_detail: Option<String>,
    pub briefing_bytes: Option<i64>,
    pub usage: Option<serde_json::Value>,
    pub report: Option<String>,
    pub created_ms: i64,
    /// Set when the run ends; the usage report sums them per month.
    pub tokens: Option<i64>,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxItem {
    pub id: String,
    pub kind: String,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub message: String,
    pub count: i64,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub resolved_ms: Option<i64>,
    pub user_id: Option<String>,
    /// The agent whose run raised it; none for items from people or the system.
    pub agent_id: Option<String>,
    /// A question's options; none when it is open-ended.
    pub choices: Option<Choices>,
}

/// The options a person picks the answer to a question from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Choices {
    /// The index of the option the agent would take.
    pub recommended: usize,
    pub options: Vec<Choice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    /// What picking it leads to, in a sentence.
    pub consequence: Option<String>,
}

/// Creates an agent from plain fields (it is stored as an AGENT.md document with revision 1).
pub fn insert_agent(
    c: &Connection,
    name: &str,
    model: &str,
    effort: &str,
    prompt: &str,
    config: &AgentConfig,
) -> anyhow::Result<Agent> {
    let doc = agents::AgentDoc {
        front: agents::front_from(name, model, Some(effort), config),
        prompt: prompt.into(),
    };
    agents::save(c, None, &doc, Who::SYSTEM).map_err(|e| match e {
        agents::SaveError::Invalid(m) => anyhow::anyhow!(m),
        agents::SaveError::Db(e) => e,
    })
}

pub fn get_agent(c: &Connection, id: &str) -> anyhow::Result<Option<Agent>> {
    let row = c
        .query_row(
            "SELECT id,name,model,effort,prompt,config,created_ms,description,title,role,reports_to,paused,
                    owner_user_id,template,department_id,json_extract(front, '$.avatar')
             FROM agents WHERE id=?1",
            [id],
            |r| {
                Ok((
                    (
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ),
                    (
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, String>(7)?,
                    ),
                    (
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, Option<String>>(9)?,
                        r.get::<_, Option<String>>(10)?,
                        r.get::<_, bool>(11)?,
                    ),
                    (
                        r.get::<_, Option<String>>(12)?,
                        r.get::<_, Option<String>>(13)?,
                        r.get::<_, String>(14)?,
                        r.get::<_, Option<String>>(15)?,
                    ),
                ))
            },
        )
        .optional()?;
    row.map(
        |(
            (id, name, model, effort),
            (prompt, config, created_ms, description),
            (title, role, reports_to, paused),
            (owner_user_id, template, department_id, avatar),
        )| {
            Ok(Agent {
                id,
                name,
                model,
                effort,
                prompt,
                config: serde_json::from_str(&config)?,
                created_ms,
                description,
                title,
                role,
                reports_to,
                paused,
                owner_user_id,
                template,
                department_id,
                avatar,
            })
        },
    )
    .transpose()
}

pub fn list_agents(c: &Connection) -> anyhow::Result<Vec<Agent>> {
    let ids: Vec<String> = c
        .prepare("SELECT id FROM agents ORDER BY name")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    ids.iter().filter_map(|id| get_agent(c, id).transpose()).collect()
}

/// The agents assigned at least one task in status `blocked`.
pub fn blocked_agents(c: &Connection) -> anyhow::Result<std::collections::HashSet<String>> {
    Ok(c.prepare(
        "SELECT DISTINCT assignee_agent_id FROM tasks WHERE status='blocked' AND assignee_agent_id IS NOT NULL",
    )?
    .query_map([], |r| r.get(0))?
    .collect::<Result<_, _>>()?)
}

pub fn insert_task(c: &Connection, n: &NewTask) -> anyhow::Result<Task> {
    let now = now_ms();
    let id = new_id();
    let department = match &n.department_id {
        Some(d) => d.clone(),
        None => super::departments::default_for_task(
            c,
            n.project_id.as_deref(),
            n.assignee_agent_id.as_deref(),
            Who::SYSTEM,
        )?,
    };
    c.execute(
        "INSERT INTO tasks(id,title,description,status,assignee_agent_id,project_id,goal_id,parent_task_id,labels,
                           priority,due_ms,created_ms,updated_ms,assignee_user_id,department_id)
         VALUES(?1,?2,?3,'open',?4,?5,?6,?7,?8,?9,?10,?11,?11,?12,?13)",
        params![
            id,
            n.title,
            n.description,
            n.assignee_agent_id,
            n.project_id,
            n.goal_id,
            n.parent_task_id,
            serde_json::to_string(&n.labels)?,
            n.priority.as_deref().unwrap_or("normal"),
            n.due_ms,
            now,
            n.assignee_user_id,
            department
        ],
    )?;
    Ok(get_task(c, &id)?.expect("just inserted"))
}

/// Shorthand used by tests and internal callers.
pub fn insert_simple_task(
    c: &Connection,
    title: &str,
    description: &str,
    assignee: Option<&str>,
) -> anyhow::Result<Task> {
    insert_task(
        c,
        &NewTask {
            title: title.into(),
            description: description.into(),
            assignee_agent_id: assignee.map(str::to_owned),
            ..Default::default()
        },
    )
}

const TASK_COLS: &str = "id,title,description,status,assignee_agent_id,project_id,goal_id,parent_task_id,labels,\
priority,due_ms,created_ms,updated_ms,assignee_user_id,held,department_id,triage";

fn task_row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        title: r.get(1)?,
        description: r.get(2)?,
        status: r.get(3)?,
        assignee_agent_id: r.get(4)?,
        project_id: r.get(5)?,
        goal_id: r.get(6)?,
        parent_task_id: r.get(7)?,
        labels: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
        priority: r.get(9)?,
        due_ms: r.get(10)?,
        created_ms: r.get(11)?,
        updated_ms: r.get(12)?,
        assignee_user_id: r.get(13)?,
        held: r.get(14)?,
        department_id: r.get(15)?,
        triage: r.get(16)?,
    })
}

pub fn get_task(c: &Connection, id: &str) -> anyhow::Result<Option<Task>> {
    Ok(
        c.query_row(&format!("SELECT {TASK_COLS} FROM tasks WHERE id=?1"), [id], task_row)
            .optional()?,
    )
}

/// Every unfinished task (of a project), plus the 500 most recently finished ones.
pub fn list_tasks(c: &Connection, project_id: Option<&str>) -> anyhow::Result<Vec<Task>> {
    let mut st = c.prepare(&format!(
        "SELECT {TASK_COLS} FROM tasks WHERE (?1 IS NULL OR project_id=?1)
           AND (status NOT IN ('done', 'cancelled') OR id IN (
             SELECT id FROM tasks WHERE (?1 IS NULL OR project_id=?1) AND status IN ('done', 'cancelled')
             ORDER BY updated_ms DESC LIMIT 500))
         ORDER BY created_ms DESC"
    ))?;
    Ok(st.query_map([project_id], task_row)?.collect::<Result<_, _>>()?)
}

/// A task's newest activity: its last edit or status change (`updated_ms`) or its newest comment.
const ACTIVITY: &str = "MAX(t.updated_ms, COALESCE((SELECT MAX(created_ms) FROM comments WHERE task_id=t.id), 0))";

/// When `?1` last read task `t`; tasks nobody read count as read when read receipts began.
const READ: &str = "COALESCE((SELECT read_ms FROM task_reads WHERE task_id=t.id AND user_id=?1),
    (SELECT CAST(value AS INTEGER) FROM meta WHERE key='task_reads_since'), 0)";

/// Per task: its newest activity and whether `user` has not seen it yet (read receipts,
/// migration 046). Without a person every task counts as read.
pub fn task_activity(
    c: &Connection,
    user: Option<&str>,
) -> anyhow::Result<std::collections::HashMap<String, (i64, bool)>> {
    let mut st = c.prepare(&format!("SELECT t.id, {ACTIVITY}, {ACTIVITY} > {READ} FROM tasks t"))?;
    let rows = st.query_map([user], |r| {
        let (id, act, unread): (String, i64, bool) = (r.get(0)?, r.get(1)?, r.get(2)?);
        Ok((id, (act, user.is_some() && unread)))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Whether `user` has not seen the newest activity on `task` yet.
pub fn is_unread(c: &Connection, user: &str, task: &str) -> anyhow::Result<bool> {
    Ok(c.query_row(
        &format!("SELECT {ACTIVITY} > {READ} FROM tasks t WHERE t.id=?2"),
        [user, task],
        |r| r.get(0),
    )
    .optional()?
    .unwrap_or(false))
}

/// Marks a task read for a person, now. Writes only when something happened since the last read,
/// so the task page polling it costs no write.
pub fn mark_read(c: &Connection, user: &str, task: &str) -> anyhow::Result<()> {
    c.execute(
        &format!(
            "INSERT INTO task_reads(user_id, task_id, read_ms) VALUES(?1, ?2, ?3)
             ON CONFLICT(user_id, task_id) DO UPDATE SET read_ms=excluded.read_ms
             WHERE read_ms <= (SELECT {ACTIVITY} FROM tasks t WHERE t.id=?2)"
        ),
        params![user, task, now_ms()],
    )?;
    Ok(())
}

/// Marks a task unread for a person until their next read.
pub fn mark_unread(c: &Connection, user: &str, task: &str) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO task_reads(user_id, task_id, read_ms) VALUES(?1, ?2, 0)
         ON CONFLICT(user_id, task_id) DO UPDATE SET read_ms=0",
        params![user, task],
    )?;
    Ok(())
}

/// Unfinished tasks that wait on another task, each with the id it waits on.
pub fn open_dependents(c: &Connection) -> anyhow::Result<Vec<(String, Task)>> {
    let mut st = c.prepare(&format!(
        "SELECT {TASK_COLS},depends_on FROM tasks JOIN task_deps ON task_deps.task_id=tasks.id
         WHERE status NOT IN ('done', 'cancelled')"
    ))?;
    Ok(st
        .query_map([], |r| Ok((r.get(17)?, task_row(r)?)))?
        .collect::<Result<_, _>>()?)
}

/// Sets a task's status and records the change in the audit log.
pub fn set_task_status(c: &Connection, who: Who, id: &str, status: &str) -> anyhow::Result<()> {
    let old: Option<String> = c
        .query_row("SELECT status FROM tasks WHERE id=?1", [id], |r| r.get(0))
        .optional()?;
    if old.as_deref() == Some(status) {
        return Ok(());
    }
    c.execute(
        "UPDATE tasks SET status=?2, updated_ms=?3 WHERE id=?1",
        params![id, status, now_ms()],
    )?;
    // Unblocked: the credential that blocked it has been dealt with.
    if old.as_deref() == Some("blocked") {
        c.execute(
            "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='auth_failure' AND resolved_ms IS NULL",
            params![id, now_ms()],
        )?;
    }
    audit::record(
        c,
        who,
        "task.status",
        id,
        &serde_json::json!({"from": old, "to": status}),
    )?;
    Ok(())
}

pub fn insert_comment(
    c: &Connection,
    task_id: &str,
    author_kind: &str,
    author_id: Option<&str>,
    body: &str,
) -> anyhow::Result<Comment> {
    let cm = Comment {
        id: new_id(),
        task_id: task_id.into(),
        author_kind: author_kind.into(),
        author_id: author_id.map(str::to_owned),
        body: body.into(),
        created_ms: now_ms(),
    };
    c.execute(
        "INSERT INTO comments(id,task_id,author_kind,author_id,body,created_ms) VALUES(?1,?2,?3,?4,?5,?6)",
        params![cm.id, cm.task_id, cm.author_kind, cm.author_id, cm.body, cm.created_ms],
    )?;
    Ok(cm)
}

/// The newest `limit` comments, oldest first.
pub fn recent_comments(c: &Connection, task_id: &str, limit: usize) -> anyhow::Result<Vec<Comment>> {
    let mut st = c.prepare(
        "SELECT id,task_id,author_kind,author_id,body,created_ms FROM comments WHERE task_id=?1
         ORDER BY created_ms DESC, id DESC LIMIT ?2",
    )?;
    let mut rows: Vec<Comment> = st
        .query_map(params![task_id, limit as i64], |r| {
            Ok(Comment {
                id: r.get(0)?,
                task_id: r.get(1)?,
                author_kind: r.get(2)?,
                author_id: r.get(3)?,
                body: r.get(4)?,
                created_ms: r.get(5)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    rows.reverse();
    Ok(rows)
}

/// The comments posted on a task since `since_ms`, chronological, without `agent`'s own: what a
/// resumed session has not seen (spec §6.4). At most the newest `limit`. A comment a run took
/// while it worked (steer) is left out once that run succeeded: its session already has it.
pub fn comments_since(
    c: &Connection,
    task_id: &str,
    since_ms: i64,
    agent: &str,
    limit: usize,
) -> anyhow::Result<Vec<Comment>> {
    let mut st = c.prepare(
        "SELECT id,task_id,author_kind,author_id,body,created_ms FROM comments
         WHERE task_id=?1 AND created_ms>=?2 AND NOT (author_kind='agent' AND author_id IS ?3)
           AND NOT EXISTS(SELECT 1 FROM steered_comments sc JOIN runs r ON r.id=sc.run_id
                          WHERE sc.comment_id=comments.id AND r.outcome='success')
         ORDER BY created_ms DESC, id DESC LIMIT ?4",
    )?;
    let mut rows: Vec<Comment> = st
        .query_map(params![task_id, since_ms, agent, limit as i64], |r| {
            Ok(Comment {
                id: r.get(0)?,
                task_id: r.get(1)?,
                author_kind: r.get(2)?,
                author_id: r.get(3)?,
                body: r.get(4)?,
                created_ms: r.get(5)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    rows.reverse();
    Ok(rows)
}

const RUN_COLS: &str = "id,agent_id,task_id,kind,trigger,status,attempt,not_before_ms,started_ms,ended_ms,pid,exit_code,\
signal,outcome,outcome_detail,briefing_bytes,usage,report,created_ms,tokens,cost_usd";

fn run_row(r: &rusqlite::Row) -> rusqlite::Result<Run> {
    Ok(Run {
        id: r.get(0)?,
        agent_id: r.get(1)?,
        task_id: r.get(2)?,
        kind: r.get(3)?,
        trigger: r.get(4)?,
        status: r.get(5)?,
        attempt: r.get(6)?,
        not_before_ms: r.get(7)?,
        started_ms: r.get(8)?,
        ended_ms: r.get(9)?,
        pid: r.get(10)?,
        exit_code: r.get(11)?,
        signal: r.get(12)?,
        outcome: r.get(13)?,
        outcome_detail: r.get(14)?,
        briefing_bytes: r.get(15)?,
        usage: r
            .get::<_, Option<String>>(16)?
            .and_then(|s| serde_json::from_str(&s).ok()),
        report: r.get(17)?,
        created_ms: r.get(18)?,
        tokens: r.get(19)?,
        cost_usd: r.get(20)?,
    })
}

pub fn get_run(c: &Connection, id: &str) -> anyhow::Result<Option<Run>> {
    Ok(
        c.query_row(&format!("SELECT {RUN_COLS} FROM runs WHERE id=?1"), [id], run_row)
            .optional()?,
    )
}

pub fn runs_for_task(c: &Connection, task_id: &str) -> anyhow::Result<Vec<Run>> {
    let mut st = c.prepare(&format!(
        "SELECT {RUN_COLS} FROM runs WHERE task_id=?1 ORDER BY created_ms, id"
    ))?;
    Ok(st.query_map([task_id], run_row)?.collect::<Result<_, _>>()?)
}

pub fn queued_runs(c: &Connection, now: i64) -> anyhow::Result<Vec<Run>> {
    let mut st = c.prepare(&format!(
        "SELECT {RUN_COLS} FROM runs WHERE status='queued' AND not_before_ms<=?1
           AND agent_id NOT IN (SELECT id FROM agents WHERE paused=1)
         ORDER BY not_before_ms, created_ms, id"
    ))?;
    Ok(st.query_map([now], run_row)?.collect::<Result<_, _>>()?)
}

/// Every queued run in start order, also those in backoff or of a paused agent (the dashboard's queue).
pub fn all_queued_runs(c: &Connection) -> anyhow::Result<Vec<Run>> {
    let mut st = c.prepare(&format!(
        "SELECT {RUN_COLS} FROM runs WHERE status='queued' ORDER BY not_before_ms, created_ms, id"
    ))?;
    Ok(st.query_map([], run_row)?.collect::<Result<_, _>>()?)
}

/// A started run on the dashboard's timeline, with its chat and, for a run that ended waiting for a
/// person, when that wait ended (None: it still waits).
pub struct TimelineRun {
    pub run: Run,
    pub chat_id: Option<String>,
    pub wait_end_ms: Option<i64>,
}

/// The runs that overlap `from..to`: started before `to`, and running, ended at `from` or later, or
/// still waiting for a person then. A wait ends when that agent's next run on the task is queued (the
/// answer wakes it), when the task leaves `blocked`, or, for a chat, when the run ends.
pub fn timeline_runs(c: &Connection, from: i64, to: i64) -> anyhow::Result<Vec<TimelineRun>> {
    let mut st = c.prepare(&format!(
        "SELECT {RUN_COLS}, chat_id,
           CASE WHEN outcome='waiting_human' THEN COALESCE(
             (SELECT MIN(n.created_ms) FROM runs n
               WHERE n.agent_id=r.agent_id AND n.task_id=r.task_id AND n.id<>r.id AND n.created_ms>=r.ended_ms),
             (SELECT t.updated_ms FROM tasks t WHERE t.id=r.task_id AND t.status<>'blocked'),
             CASE WHEN r.task_id IS NULL THEN r.ended_ms END) END
         FROM runs r
         WHERE started_ms IS NOT NULL AND started_ms<?2 AND (ended_ms IS NULL OR ended_ms>=?1 OR outcome='waiting_human')
         ORDER BY started_ms, id"
    ))?;
    let rows = st.query_map([from, to], |r| {
        Ok(TimelineRun {
            run: run_row(r)?,
            chat_id: r.get(21)?,
            wait_end_ms: r.get(22)?,
        })
    })?;
    let mut out = Vec::new();
    for t in rows {
        let t = t?;
        let waits = t.run.outcome.as_deref() == Some("waiting_human");
        // Only waiting runs come back when they ended before `from`: keep those still waiting then.
        if t.run.ended_ms.is_none_or(|e| e >= from) || (waits && t.wait_end_ms.is_none_or(|e| e >= from)) {
            out.push(t);
        }
    }
    Ok(out)
}

/// A person's decision on the timeline: an approval, a plan, a mail, an agent change, an answer, a
/// gate request or a delivery review.
#[derive(Debug, Serialize)]
pub struct Decision {
    pub user_id: String,
    pub ts_ms: i64,
    /// approval, plan, mail, proposal, answer, gate or review.
    pub kind: String,
    /// Allowed, approved, sent, applied or passed on; None for an answer.
    pub ok: Option<bool>,
    pub task_id: Option<String>,
    /// The agent it was about; an agent change without a task is seen as that agent.
    #[serde(skip)]
    pub agent_id: Option<String>,
}

/// Decisions by members between `from` and `to`, oldest first. An answer is the newest person's
/// comment on the task between the question and its resolution (the comment resolves it).
/// An open question (kind `question`) counts as asked of its addressee, else of the person who
/// created the task (who is notified of it); questions on tasks an agent created go to nobody. It
/// shows however long ago it was asked, as long as it is still open.
pub fn timeline_decisions(c: &Connection, from: i64, to: i64) -> anyhow::Result<Vec<Decision>> {
    let mut st = c.prepare(
        "SELECT * FROM (
           SELECT decided_by AS user_id, decided_ms AS ts_ms, 'approval', status='allowed', task_id, agent_id FROM approvals
             WHERE decided_ms>=?1 AND decided_ms<?2
           UNION ALL SELECT decided_by, decided_ms, 'plan', status='approved', task_id, agent_id FROM plans
             WHERE decided_ms>=?1 AND decided_ms<?2
           UNION ALL SELECT decided_by, decided_ms, 'mail', status='sent', task_id, agent_id FROM mails
             WHERE decided_ms>=?1 AND decided_ms<?2
           UNION ALL SELECT decided_by, decided_ms, 'proposal', status='applied', task_id, agent_id FROM proposals
             WHERE decided_ms>=?1 AND decided_ms<?2
           UNION ALL SELECT
             (SELECT cm.author_id FROM comments cm WHERE cm.task_id=i.task_id AND cm.author_kind='human'
                AND cm.created_ms BETWEEN i.created_ms AND i.resolved_ms ORDER BY cm.created_ms DESC LIMIT 1),
             i.resolved_ms, 'answer', NULL, i.task_id, NULL FROM inbox i
             WHERE i.kind='question' AND i.resolved_ms>=?1 AND i.resolved_ms<?2
           UNION ALL SELECT
             COALESCE(i.user_id, CASE WHEN t.created_by_kind='human' THEN t.created_by_id END),
             i.created_ms, 'question', NULL, i.task_id, r.agent_id
             FROM inbox i LEFT JOIN tasks t ON t.id=i.task_id LEFT JOIN runs r ON r.id=i.run_id
             WHERE i.kind='question' AND i.resolved_ms IS NULL AND i.created_ms<?2
           -- Gate and delivery-review decisions keep their decider in the audit log only. A gate
           -- request decided at the gate itself has none, so it is not here.
           -- shortcut: audit has no index on ts_ms, so these scan it; add one if the timeline gets slow.
           UNION ALL SELECT a.actor_id, a.ts_ms, 'gate', json_extract(a.detail, '$.approve'), g.task_id, g.agent_id
             FROM audit a JOIN gate_requests g ON g.id=a.target
             WHERE a.action='gate.decide' AND a.actor_kind='human' AND a.ts_ms>=?1 AND a.ts_ms<?2
           UNION ALL SELECT a.actor_id, a.ts_ms, 'review', json_extract(a.detail, '$.approve'), a.target, NULL
             FROM audit a
             WHERE a.action='task.release' AND a.actor_kind='human' AND a.ts_ms>=?1 AND a.ts_ms<?2
         )
         WHERE user_id IN (SELECT user_id FROM members)
         ORDER BY ts_ms",
    )?;
    let rows = st.query_map([from, to], |r| {
        Ok(Decision {
            user_id: r.get(0)?,
            ts_ms: r.get(1)?,
            kind: r.get(2)?,
            ok: r.get(3)?,
            task_id: r.get(4)?,
            agent_id: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn running_runs(c: &Connection) -> anyhow::Result<Vec<Run>> {
    let mut st = c.prepare(&format!("SELECT {RUN_COLS} FROM runs WHERE status='running'"))?;
    Ok(st.query_map([], run_row)?.collect::<Result<_, _>>()?)
}

pub fn count_by_status(c: &Connection, status: &str) -> anyhow::Result<i64> {
    Ok(c.query_row("SELECT COUNT(*) FROM runs WHERE status=?1", [status], |r| r.get(0))?)
}

/// Inserts a queued run unless one is already queued for the same agent and task (wakes coalesce).
/// Callers that combine it with other writes wrap it in their transaction.
pub fn enqueue_run(
    c: &Connection,
    agent_id: &str,
    task_id: &str,
    trigger: &str,
    attempt: i64,
    not_before_ms: i64,
) -> anyhow::Result<Option<String>> {
    enqueue_run_at(c, agent_id, task_id, trigger, attempt, not_before_ms, now_ms())
}

/// `enqueue_run` for a wake that happened at `created_ms` (a comment a running run did not take):
/// the run counts as queued from then on (`closed_since`).
pub fn enqueue_run_at(
    c: &Connection,
    agent_id: &str,
    task_id: &str,
    trigger: &str,
    attempt: i64,
    not_before_ms: i64,
    created_ms: i64,
) -> anyhow::Result<Option<String>> {
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE agent_id=?1 AND task_id=?2 AND status='queued')",
        params![agent_id, task_id],
        |r| r.get(0),
    )?;
    if exists {
        // A queued run takes over a review or a person's decision, which allow more than other
        // wakes (moving a reviewed task on; running on a task blocked for that decision).
        // So does a lead's triage: the task is not this agent's, and only that trigger may run on it.
        if matches!(trigger, "review" | "approval" | "triage") {
            // A person's decision does not wait out a retry's backoff either.
            c.execute(
                "UPDATE runs SET trigger=?3, not_before_ms=MIN(not_before_ms, ?4)
                 WHERE agent_id=?1 AND task_id=?2 AND status='queued' AND trigger NOT IN ('review', 'approval')",
                params![agent_id, task_id, trigger, not_before_ms],
            )?;
        }
        // A person stepping in while a retry waits out its backoff: the agent runs now, and as a
        // run that person caused (which starts a new failure streak). A mentioned agent's retry is
        // taken over by a new mention only: its trigger is what limits it to answering.
        if matches!(trigger, "assignment" | "comment" | "mention" | "reopened") {
            c.execute(
                "UPDATE runs SET trigger=?3, not_before_ms=MIN(not_before_ms, ?4)
                 WHERE agent_id=?1 AND task_id=?2 AND status='queued'
                   AND (trigger='retry' OR (trigger='mention_retry' AND ?3='mention'))",
                params![agent_id, task_id, trigger, not_before_ms],
            )?;
        }
        // A nudge to finish gives way to any real wake: the agent should read the comment, the
        // finished sub-tasks or the hand-over, not be told only that its last run set no status.
        // Mentions stay out: their triggers limit the run to answering.
        if !matches!(trigger, "continue" | "mention" | "agent_mention" | "mention_retry") {
            c.execute(
                "UPDATE runs SET trigger=?3, not_before_ms=MIN(not_before_ms, ?4)
                 WHERE agent_id=?1 AND task_id=?2 AND status='queued' AND trigger='continue'",
                params![agent_id, task_id, trigger, not_before_ms],
            )?;
        }
        // The agent now owns the task: a waiting answer-only run becomes a working run.
        if matches!(trigger, "assignment" | "reopened") {
            c.execute(
                "UPDATE runs SET trigger=?3, not_before_ms=MIN(not_before_ms, ?4)
                 WHERE agent_id=?1 AND task_id=?2 AND status='queued'
                   AND trigger IN ('mention', 'agent_mention', 'mention_retry')",
                params![agent_id, task_id, trigger, not_before_ms],
            )?;
        }
        return Ok(None);
    }
    let id = new_id();
    c.execute(
        "INSERT INTO runs(id,agent_id,task_id,kind,trigger,status,attempt,not_before_ms,created_ms)
         VALUES(?1,?2,?3,'task',?4,'queued',?5,?6,?7)",
        params![id, agent_id, task_id, trigger, attempt, not_before_ms, created_ms],
    )?;
    Ok(Some(id))
}

/// Deletes up to `limit` protocol lines of runs that ended before `before_ms`, and as many chat
/// steps seen before it; returns how many, so callers delete in small batches and never hold the database for long.
pub fn prune_protocols(c: &Connection, before_ms: i64, limit: i64) -> anyhow::Result<usize> {
    let events = c.execute(
        "DELETE FROM run_events WHERE rowid IN (
           SELECT e.rowid FROM run_events e JOIN runs r ON r.id=e.run_id
           WHERE r.status='finished' AND r.ended_ms<?1 LIMIT ?2)",
        params![before_ms, limit],
    )?;
    // A chat's steps go with the protocol they came from; its messages stay.
    let steps = c.execute(
        "DELETE FROM chat_steps WHERE rowid IN (SELECT rowid FROM chat_steps WHERE created_ms<?1 LIMIT ?2)",
        params![before_ms, limit],
    )?;
    Ok(events + steps)
}

/// Claims a queued run and notes the department it runs for (org model §8): its task's, so work
/// for another department counts there. Returns false if something else claimed it first.
pub fn mark_running(c: &Connection, run_id: &str) -> anyhow::Result<bool> {
    Ok(c.execute(
        "UPDATE runs SET status='running', started_ms=?2,
                department_id=(SELECT department_id FROM tasks WHERE id=runs.task_id)
         WHERE id=?1 AND status='queued'",
        params![run_id, now_ms()],
    )? == 1)
}

/// Whether the department of a queued run's task already runs as many task runs as it may.
pub fn department_full(c: &Connection, run_id: &str) -> anyhow::Result<bool> {
    Ok(c.query_row(
        "SELECT d.run_limit <= (SELECT COUNT(*) FROM runs x
                                WHERE x.status='running' AND x.kind='task' AND x.department_id=d.id)
         FROM runs r JOIN tasks t ON t.id=r.task_id JOIN departments d ON d.id=t.department_id WHERE r.id=?1",
        [run_id],
        |r| r.get::<_, Option<bool>>(0),
    )
    .optional()?
    .flatten()
    .unwrap_or(false))
}

pub fn set_run_pid(c: &Connection, run_id: &str, pid: u32, briefing_bytes: usize) -> anyhow::Result<()> {
    c.execute(
        "UPDATE runs SET pid=?2, briefing_bytes=?3 WHERE id=?1",
        params![run_id, pid, briefing_bytes as i64],
    )?;
    Ok(())
}

pub struct Finish<'a> {
    pub outcome: &'a str,
    pub detail: Option<&'a str>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub usage: Option<&'a serde_json::Value>,
    pub report: Option<&'a str>,
}

/// Finishes a run that is still `running`. Returns false if it was already finished.
pub fn finish_run(c: &Connection, run_id: &str, f: &Finish) -> anyhow::Result<bool> {
    let n = c.execute(
        "UPDATE runs SET status='finished', ended_ms=?2, outcome=?3, outcome_detail=?4, exit_code=?5, signal=?6,
         usage=?7, report=?8 WHERE id=?1 AND status='running'",
        params![
            run_id,
            now_ms(),
            f.outcome,
            f.detail,
            f.exit_code,
            f.signal,
            f.usage.map(|u| u.to_string()),
            f.report
        ],
    )?;
    Ok(n == 1)
}

pub const FAILURE_OUTCOMES: &[&str] = &["error", "crashed", "timeout_silence", "timeout_max_runtime"];

/// Failed runs in a row, counted back from the newest finished run of this agent on this task.
/// Runs that neither failed nor succeeded (stops, shutdowns, rate limits) do not break the streak.
/// A run a person caused (assignment, comment, mention, reopening) starts a new streak.
pub fn consecutive_failures(c: &Connection, agent_id: &str, task_id: &str) -> anyhow::Result<u32> {
    streak(c, agent_id, task_id, |outcome| match outcome {
        o if FAILURE_OUTCOMES.contains(&o) => Some(true),
        // Neither success nor failure: they neither count nor end the streak.
        "stopped" | "interrupted" | "rate_limited" | "credit_exhausted" | "resume_failed" | "waiting_human" => {
            Some(false)
        }
        _ => None,
    })
}

/// Interrupted runs in a row, counted back like `consecutive_failures`. Any other outcome ends it.
pub fn consecutive_interruptions(c: &Connection, agent_id: &str, task_id: &str) -> anyhow::Result<u32> {
    streak(c, agent_id, task_id, |outcome| {
        (outcome == "interrupted").then_some(true)
    })
}

/// Counts back from the newest finished run. `counts` says whether an outcome counts; `None` ends
/// the streak.
fn streak(c: &Connection, agent_id: &str, task_id: &str, counts: impl Fn(&str) -> Option<bool>) -> anyhow::Result<u32> {
    let mut st = c.prepare(
        "SELECT outcome, trigger FROM runs WHERE agent_id=?1 AND task_id=?2 AND status='finished'
         ORDER BY ended_ms DESC, id DESC",
    )?;
    let rows = st.query_map(params![agent_id, task_id], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut n = 0;
    for row in rows {
        let (outcome, trigger) = row?;
        match outcome.as_deref().and_then(&counts) {
            Some(true) => n += 1,
            Some(false) => {}
            None => break,
        }
        if matches!(
            trigger.as_str(),
            "assignment" | "comment" | "mention" | "reopened" | "approval"
        ) {
            break;
        }
    }
    Ok(n)
}

pub fn insert_event(c: &Connection, run_id: &str, seq: u64, ts_ms: i64, event: &str) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO run_events(run_id,seq,ts_ms,event) VALUES(?1,?2,?3,?4)",
        params![run_id, seq as i64, ts_ms, event],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEvent {
    pub seq: i64,
    pub ts_ms: i64,
    pub event: String,
}

pub fn events_after(c: &Connection, run_id: &str, after: i64, limit: i64) -> anyhow::Result<Vec<RunEvent>> {
    let mut st =
        c.prepare("SELECT seq,ts_ms,event FROM run_events WHERE run_id=?1 AND seq>?2 ORDER BY seq LIMIT ?3")?;
    Ok(st
        .query_map(params![run_id, after, limit], |r| {
            Ok(RunEvent {
                seq: r.get(0)?,
                ts_ms: r.get(1)?,
                event: r.get(2)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

/// One open item per (task, kind): a repeated problem bumps `count` instead of adding items.
pub fn upsert_inbox(
    c: &Connection,
    kind: &str,
    task_id: Option<&str>,
    run_id: Option<&str>,
    message: &str,
) -> anyhow::Result<()> {
    upsert_inbox_ref(c, kind, task_id, run_id, None, message)
}

/// A shared item that belongs to no task: one open item per distinct message, however many tasks
/// and chats run into it.
pub fn upsert_notice(c: &Connection, kind: &str, run_id: &str, message: &str) -> anyhow::Result<()> {
    let now = now_ms();
    let updated = c.execute(
        "UPDATE inbox SET count=count+1, run_id=?3, updated_ms=?4
         WHERE kind=?1 AND message=?2 AND task_id IS NULL AND user_id IS NULL AND resolved_ms IS NULL",
        params![kind, message, run_id, now],
    )?;
    if updated == 0 {
        c.execute(
            "INSERT INTO inbox(id,kind,run_id,message,created_ms,updated_ms) VALUES(?1,?2,?3,?4,?5,?5)",
            params![new_id(), kind, run_id, message, now],
        )?;
    }
    super::notify::queue(c, None, kind, None, message)
}

/// `upsert_inbox` for an item about one decidable thing (an approval, plan, mail, gate request,
/// agent change or held task), whose notification names it so Telegram can offer buttons.
pub fn upsert_inbox_ref(
    c: &Connection,
    kind: &str,
    task_id: Option<&str>,
    run_id: Option<&str>,
    ref_id: Option<&str>,
    message: &str,
) -> anyhow::Result<()> {
    upsert_item(c, kind, task_id, run_id, message)?;
    super::notify::queue_ref(c, None, kind, task_id, ref_id, message)
}

/// An agent's question, which replaces its open one on the task. `text` is what the notification
/// says. With options, the notification names this wording of the question, so a button on an
/// earlier one answers nothing.
pub fn upsert_question(
    c: &Connection,
    task_id: &str,
    run_id: &str,
    message: &str,
    text: &str,
    choices: Option<&Choices>,
) -> anyhow::Result<()> {
    upsert_item(c, "question", Some(task_id), Some(run_id), message)?;
    let wording: String = c.query_row(
        "UPDATE inbox SET choices=?2
         WHERE kind='question' AND task_id=?1 AND user_id IS NULL AND resolved_ms IS NULL
         RETURNING id || ':' || updated_ms",
        params![task_id, choices.map(serde_json::to_string).transpose()?],
        |r| r.get(0),
    )?;
    let ref_id = choices.map(|_| wording.as_str());
    super::notify::queue_ref(c, None, "question", Some(task_id), ref_id, text)
}

/// The shared inbox item alone, without a notification.
pub(super) fn upsert_item(
    c: &Connection,
    kind: &str,
    task_id: Option<&str>,
    run_id: Option<&str>,
    message: &str,
) -> anyhow::Result<()> {
    let now = now_ms();
    let updated = c.execute(
        "UPDATE inbox SET count=count+1, message=?3, run_id=?4, updated_ms=?5
         WHERE kind=?1 AND task_id IS ?2 AND user_id IS NULL AND resolved_ms IS NULL",
        params![kind, task_id, message, run_id, now],
    )?;
    if updated == 0 {
        c.execute(
            "INSERT INTO inbox(id,kind,task_id,run_id,message,created_ms,updated_ms) VALUES(?1,?2,?3,?4,?5,?6,?6)",
            params![new_id(), kind, task_id, run_id, message, now],
        )?;
    }
    Ok(())
}

/// An inbox item for one person. One open item per (person, kind, task).
pub fn notify_user(c: &Connection, user: &str, kind: &str, task_id: Option<&str>, message: &str) -> anyhow::Result<()> {
    notify_user_from(c, user, kind, task_id, None, None, message)
}

/// `notify_user` for an item about one decidable thing (see `upsert_inbox_ref`).
pub fn notify_user_ref(
    c: &Connection,
    user: &str,
    kind: &str,
    task_id: Option<&str>,
    ref_id: Option<&str>,
    message: &str,
) -> anyhow::Result<()> {
    notify_user_from(c, user, kind, task_id, None, ref_id, message)
}

/// `notify_user` for an item a run raised: the run names its sender.
fn notify_user_from(
    c: &Connection,
    user: &str,
    kind: &str,
    task_id: Option<&str>,
    run_id: Option<&str>,
    ref_id: Option<&str>,
    message: &str,
) -> anyhow::Result<()> {
    let now = now_ms();
    let updated = c.execute(
        "UPDATE inbox SET count=count+1, message=?4, run_id=?6, updated_ms=?5
         WHERE user_id=?1 AND kind=?2 AND task_id IS ?3 AND resolved_ms IS NULL",
        params![user, kind, task_id, message, now, run_id],
    )?;
    if updated == 0 {
        c.execute(
            "INSERT INTO inbox(id,kind,task_id,run_id,message,created_ms,updated_ms,user_id) VALUES(?1,?2,?3,?4,?5,?6,?6,?7)",
            params![new_id(), kind, task_id, run_id, message, now, user],
        )?;
    }
    super::notify::queue_ref(c, Some(user), kind, task_id, ref_id, message)?;
    Ok(())
}

/// The person who created the task, if a person did.
fn creator(c: &Connection, task_id: &str) -> anyhow::Result<Option<String>> {
    Ok(c.query_row(
        "SELECT created_by_id FROM tasks WHERE id=?1 AND created_by_kind='human'",
        [task_id],
        |r| r.get(0),
    )
    .optional()?
    .flatten())
}

/// A manager's report once its sub-tasks are finished, for the person who created the parent task.
/// The notification names the run, so each roll-up is sent, also within the hour.
pub fn notify_roll_up(c: &Connection, task_id: &str, run_id: &str, message: &str) -> anyhow::Result<()> {
    match creator(c, task_id)? {
        Some(u) => notify_user_from(c, &u, "roll_up", Some(task_id), Some(run_id), Some(run_id), message),
        None => Ok(()),
    }
}

/// A `review` notice for the person who created the task; without one it is shared.
pub fn notify_review(c: &Connection, task_id: &str, run_id: Option<&str>, message: &str) -> anyhow::Result<()> {
    match creator(c, task_id)? {
        Some(u) => notify_user_from(c, &u, "review", Some(task_id), run_id, None, message),
        None => upsert_inbox(c, "review", Some(task_id), run_id, message),
    }
}

/// Every open item; who sees which is `authz::visible`'s call.
pub fn open_inbox(c: &Connection) -> anyhow::Result<Vec<InboxItem>> {
    let mut st = c.prepare(
        "SELECT i.id,i.kind,i.task_id,i.run_id,i.message,i.count,i.created_ms,i.updated_ms,i.resolved_ms,i.user_id,r.agent_id,
                i.choices
         FROM inbox i LEFT JOIN runs r ON r.id=i.run_id
         WHERE i.resolved_ms IS NULL ORDER BY i.updated_ms DESC",
    )?;
    Ok(st
        .query_map([], |r| {
            Ok(InboxItem {
                id: r.get(0)?,
                kind: r.get(1)?,
                task_id: r.get(2)?,
                run_id: r.get(3)?,
                message: r.get(4)?,
                count: r.get(5)?,
                created_ms: r.get(6)?,
                updated_ms: r.get(7)?,
                resolved_ms: r.get(8)?,
                user_id: r.get(9)?,
                agent_id: r.get(10)?,
                choices: choices_of(r, 11)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

/// Reads an inbox row's `choices` column.
pub fn choices_of(r: &rusqlite::Row, column: usize) -> rusqlite::Result<Option<Choices>> {
    let json: Option<String> = r.get(column)?;
    json.map(|j| serde_json::from_str(&j))
        .transpose()
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, e.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    fn setup() -> (Connection, Agent, Task) {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let a = insert_agent(&c, "a", "fake:success", "medium", "p", &AgentConfig::default()).unwrap();
        let t = insert_simple_task(&c, "t", "d", Some(&a.id)).unwrap();
        (c, a, t)
    }

    #[test]
    fn listing_keeps_every_open_task_and_the_latest_finished() {
        let (c, _a, t) = setup();
        c.execute("UPDATE tasks SET created_ms=0 WHERE id=?1", [&t.id]).unwrap();
        for i in 0..600 {
            let d = insert_simple_task(&c, &format!("d{i}"), "", None).unwrap();
            c.execute(
                "UPDATE tasks SET status='done', updated_ms=?2 WHERE id=?1",
                params![d.id, i],
            )
            .unwrap();
        }
        let list = list_tasks(&c, None).unwrap();
        assert!(
            list.iter().any(|x| x.id == t.id),
            "the oldest open task is still listed"
        );
        assert_eq!(list.iter().filter(|x| x.status == "done").count(), 500);
        assert!(list.iter().any(|x| x.title == "d599") && !list.iter().any(|x| x.title == "d0"));
    }

    #[test]
    fn enqueue_coalesces() {
        let (c, a, t) = setup();
        assert!(enqueue_run(&c, &a.id, &t.id, "assignment", 1, 0).unwrap().is_some());
        assert!(enqueue_run(&c, &a.id, &t.id, "comment", 1, 0).unwrap().is_none());
    }

    #[test]
    fn a_person_cuts_a_retry_backoff_short() {
        let (c, a, t) = setup();
        let later = now_ms() + 3_600_000;
        let id = enqueue_run(&c, &a.id, &t.id, "retry", 2, later).unwrap().unwrap();
        let now = now_ms();
        assert!(enqueue_run(&c, &a.id, &t.id, "comment", 1, now).unwrap().is_none());
        let r = get_run(&c, &id).unwrap().unwrap();
        assert_eq!((r.trigger.as_str(), r.not_before_ms), ("comment", now));
        // A mentioned agent's retry: a comment leaves it (and its limits) alone, a new mention runs it now.
        c.execute(
            "UPDATE runs SET trigger='mention_retry', not_before_ms=?2 WHERE id=?1",
            params![id, later],
        )
        .unwrap();
        assert!(enqueue_run(&c, &a.id, &t.id, "comment", 1, now).unwrap().is_none());
        assert_eq!(get_run(&c, &id).unwrap().unwrap().trigger, "mention_retry");
        assert!(enqueue_run(&c, &a.id, &t.id, "mention", 1, now).unwrap().is_none());
        let r = get_run(&c, &id).unwrap().unwrap();
        assert_eq!((r.trigger.as_str(), r.not_before_ms), ("mention", now));
        // A person's approval also starts a waiting run now.
        c.execute(
            "UPDATE runs SET trigger='retry', not_before_ms=?2 WHERE id=?1",
            params![id, later],
        )
        .unwrap();
        assert!(enqueue_run(&c, &a.id, &t.id, "approval", 1, now).unwrap().is_none());
        let r = get_run(&c, &id).unwrap().unwrap();
        assert_eq!((r.trigger.as_str(), r.not_before_ms), ("approval", now));
    }

    #[test]
    fn owning_the_task_lifts_a_waiting_mention_run() {
        let (c, a, t) = setup();
        let id = enqueue_run(&c, &a.id, &t.id, "mention", 1, 0).unwrap().unwrap();
        for waiting in ["mention", "agent_mention", "mention_retry"] {
            for owning in ["assignment", "reopened"] {
                c.execute("UPDATE runs SET trigger=?2 WHERE id=?1", params![id, waiting])
                    .unwrap();
                assert!(enqueue_run(&c, &a.id, &t.id, owning, 1, 0).unwrap().is_none());
                assert_eq!(get_run(&c, &id).unwrap().unwrap().trigger, owning, "{waiting}");
            }
        }
    }

    #[test]
    fn streak_skips_neutral_outcomes() {
        let (c, a, t) = setup();
        for outcome in ["success", "crashed", "rate_limited", "error"] {
            let id = enqueue_run(&c, &a.id, &t.id, "x", 1, 0).unwrap().unwrap();
            mark_running(&c, &id).unwrap();
            let f = Finish {
                outcome,
                detail: None,
                exit_code: None,
                signal: None,
                usage: None,
                report: None,
            };
            finish_run(&c, &id, &f).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(consecutive_failures(&c, &a.id, &t.id).unwrap(), 2);
    }

    #[test]
    fn interruptions_in_a_row_are_counted() {
        let (c, a, t) = setup();
        let run = |trigger: &str, outcome| {
            let id = enqueue_run(&c, &a.id, &t.id, trigger, 1, 0).unwrap().unwrap();
            mark_running(&c, &id).unwrap();
            let f = Finish {
                outcome,
                detail: None,
                exit_code: None,
                signal: None,
                usage: None,
                report: None,
            };
            finish_run(&c, &id, &f).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
            consecutive_interruptions(&c, &a.id, &t.id).unwrap()
        };
        assert_eq!(run("x", "interrupted"), 1);
        assert_eq!(run("x", "crashed"), 0, "anything else ends the row");
        assert_eq!(run("x", "interrupted"), 1);
        assert_eq!(run("x", "interrupted"), 2);
        assert_eq!(run("comment", "interrupted"), 1, "a person starts a new one");
        assert_eq!(run("x", "interrupted"), 2);
    }

    #[test]
    fn human_wake_starts_new_streak() {
        let (c, a, t) = setup();
        for trigger in ["assignment", "retry", "retry", "comment", "retry"] {
            let id = enqueue_run(&c, &a.id, &t.id, trigger, 1, 0).unwrap().unwrap();
            mark_running(&c, &id).unwrap();
            let f = Finish {
                outcome: "crashed",
                detail: None,
                exit_code: None,
                signal: None,
                usage: None,
                report: None,
            };
            assert!(finish_run(&c, &id, &f).unwrap());
            assert!(
                !finish_run(&c, &id, &f).unwrap(),
                "a finished run is never finished twice"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(consecutive_failures(&c, &a.id, &t.id).unwrap(), 2);
    }

    #[test]
    fn inbox_upsert_counts() {
        let (c, _a, t) = setup();
        // A person's own item of the same kind stays theirs; the shared one is kept apart.
        notify_user(&c, "u1", "run_failing", Some(&t.id), "yours").unwrap();
        upsert_inbox(&c, "run_failing", Some(&t.id), None, "m1").unwrap();
        upsert_inbox(&c, "run_failing", Some(&t.id), None, "m2").unwrap();
        let mine: String = c
            .query_row("SELECT message FROM inbox WHERE user_id='u1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mine, "yours");
        c.execute("DELETE FROM inbox WHERE user_id='u1'", []).unwrap();
        let items = open_inbox(&c).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].count, 2);
        assert_eq!(items[0].message, "m2");
    }

    #[test]
    fn inbox_items_name_the_agent_whose_run_raised_them() {
        let (c, a, t) = setup();
        let run = enqueue_run(&c, &a.id, &t.id, "assigned", 1, 0).unwrap().unwrap();
        upsert_inbox(&c, "question", Some(&t.id), Some(&run), "why?").unwrap();
        notify_user(&c, "u1", "reminder", Some(&t.id), "due").unwrap();
        // The review notice goes to the person who created the task and still names the agent.
        c.execute(
            "UPDATE tasks SET created_by_kind='human', created_by_id='u2' WHERE id=?1",
            [&t.id],
        )
        .unwrap();
        notify_review(&c, &t.id, Some(&run), "done, please look").unwrap();
        let sender = |kind: &str| {
            open_inbox(&c)
                .unwrap()
                .into_iter()
                .find(|i| i.kind == kind)
                .unwrap()
                .agent_id
        };
        assert_eq!(sender("question").as_deref(), Some(a.id.as_str()));
        assert_eq!(sender("review").as_deref(), Some(a.id.as_str()));
        assert_eq!(sender("reminder"), None);
    }

    #[test]
    fn agent_config_parses_spec_fields() {
        let cfg: AgentConfig = serde_json::from_str(
            r#"{"limits":{"silence_timeout_min":10,"max_run_min":60},"retry":{"mode":"fixed","attempts":2},"ask_human":"assume"}"#,
        )
        .unwrap();
        assert_eq!(cfg.retry, RetryPolicy::Fixed { attempts: 2 });
        assert_eq!(cfg.ask_human, AskHuman::Assume);
        assert!(serde_json::from_str::<AgentConfig>(r#"{"limits":{"silence":1}}"#).is_err());
    }

    #[test]
    fn old_protocols_are_pruned_in_batches_and_recent_ones_kept() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let a = insert_agent(&c, "a", "m", "medium", "p", &Default::default())
            .unwrap()
            .id;
        let t = insert_simple_task(&c, "t", "d", Some(&a)).unwrap().id;
        let run = |ended: i64| {
            let id = enqueue_run(&c, &a, &t, "x", 1, 0).unwrap().unwrap();
            mark_running(&c, &id).unwrap();
            for seq in 0..3 {
                insert_event(&c, &id, seq, 0, "{}").unwrap();
            }
            c.execute(
                "UPDATE runs SET status='finished', ended_ms=?2 WHERE id=?1",
                params![id, ended],
            )
            .unwrap();
            id
        };
        let old = run(1_000);
        let recent = run(9_000);
        assert_eq!(prune_protocols(&c, 5_000, 2).unwrap(), 2, "one batch at a time");
        assert_eq!(prune_protocols(&c, 5_000, 2).unwrap(), 1);
        assert_eq!(prune_protocols(&c, 5_000, 2).unwrap(), 0);
        assert!(events_after(&c, &old, -1, 10).unwrap().is_empty());
        assert_eq!(events_after(&c, &recent, -1, 10).unwrap().len(), 3);
    }
}
