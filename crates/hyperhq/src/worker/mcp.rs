//! HyperHQ's own tools for agents (spec §8), served on the worker socket under `/mcp/*` and
//! reached by the CLI through `hyperhq mcp-stdio`. Every call carries the run's token; the tools
//! act as that agent. Changes are limited to its run's task, its sub-tasks and tasks it created;
//! reading tasks, comments and documents covers what `authz::visible` shows the agent.

use std::sync::Arc;

use axum::Json;
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::agents;
use super::api::{self, ApiError, ApiResult, TaskUpdate, WorkerState, db, task_or_404};
use super::audit::{self, Who};
use super::authz::{Actor, ActorKind, Object, visible};
use super::documents;
use super::domain;
use super::store::{self, Choice, Choices, NewTask};
use crate::run::outcome::StopReason;

/// The run a tool call belongs to.
#[derive(Debug, Clone)]
pub struct RunCaller {
    pub run_id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub task_id: String,
    /// A run started by an @mention works on someone else's task: it may read and comment only.
    pub mentioned: bool,
    /// A person's mention on a finished task: this run may make the task its own (`take_over`).
    pub takes_over: bool,
    /// A run woken to review the task (review gate or after completion): it may move the task on.
    pub reviewing: bool,
    /// A department lead woken to give an inbox task to someone: it must not close the task itself.
    pub triaging: bool,
    /// A live chat: no task of its own (`task_id` is empty), so only `CHAT_TOOLS`.
    pub chat: bool,
    /// The remote runner this run is on; `None` on the server.
    pub runner: Option<String>,
}

/// Whether a run with this trigger only answers a mention.
pub fn mentioned(trigger: &str) -> bool {
    matches!(trigger, "mention" | "agent_mention" | "mention_retry")
}

/// What an agent may do from a chat: read, and answer its own permission prompts. Everything that
/// changes work goes through a task ("turn into task").
const CHAT_TOOLS: &[&str] = &["get_task", "get_comments", "search", "read_knowledge", "approve"];

impl RunCaller {
    /// The runner whose root helper this run may ask for a command.
    fn sudo_runner(&self) -> Option<&str> {
        // Not review or triage: the wake of a later decision is dropped for a non-assignee.
        let own_task = !self.chat && !self.mentioned && !self.reviewing && !self.triaging;
        self.runner.as_deref().filter(|_| own_task)
    }

    /// Whether this run may get `server_read`, `server_run` and (not on a runner) `server_session`
    /// (if its agent has `servers`): it works on its own task, so a later decision can wake it.
    pub(super) fn may_use_servers(&self) -> bool {
        !self.chat && !self.not_assignee()
    }

    /// A run on a task that is not its agent's (mention, review, triage): a person's decision
    /// would wake a run `not_runnable` drops, so it gets no card and no pass and asks in a comment.
    pub(super) fn not_assignee(&self) -> bool {
        self.mentioned || self.reviewing || self.triaging
    }

    pub(super) fn actor(&self) -> Actor {
        Actor {
            kind: ActorKind::Agent,
            id: self.agent_id.clone(),
            name: self.agent_name.clone(),
            role: None,
            scopes: vec![],
        }
    }
}

impl FromRequestParts<Arc<WorkerState>> for RunCaller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &Arc<WorkerState>) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Run "))
            .ok_or(ApiError::Unauthorized)?;
        let hash = crate::auth::sha256_hex(token);
        // Through the front (from outside) only a remote runner's run may use its token: a token
        // leaked from a run on the server is worth nothing beyond the server.
        let via_front = st.is_front_secret(parts.headers.get("x-hyperhq-front").and_then(|v| v.to_str().ok()));
        let caller = db(st, move |c| {
            let caller = c
                .query_row(
                    "SELECT r.id, r.agent_id, a.name, r.task_id, r.trigger, r.kind, r.runner,
                   r.trigger IN ('mention', 'mention_retry') AND t.status IS 'done'
                 FROM runs r JOIN agents a ON a.id=r.agent_id LEFT JOIN tasks t ON t.id=r.task_id
                 WHERE r.token_hash=?1 AND r.status='running' AND (r.task_id IS NOT NULL OR r.kind='chat')
                   AND (?2 = 0 OR r.runner IS NOT NULL)",
                    params![hash, via_front],
                    |r| {
                        Ok(RunCaller {
                            run_id: r.get(0)?,
                            agent_id: r.get(1)?,
                            agent_name: r.get(2)?,
                            task_id: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                            mentioned: mentioned(&r.get::<_, String>(4)?),
                            reviewing: r.get::<_, String>(4)? == "review",
                            triaging: r.get::<_, String>(4)? == "triage",
                            chat: r.get::<_, String>(5)? == "chat",
                            runner: r.get(6)?,
                            takes_over: r.get(7)?,
                        })
                    },
                )
                .optional()?;
            Ok(caller)
        })
        .await?;
        caller.ok_or(ApiError::Unauthorized)
    }
}

fn schema(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

pub fn tools() -> Vec<Value> {
    let task_id = json!({"type": "string", "description": "Defaults to the task of this run."});
    vec![
        json!({"name": "get_task", "description": "Read a task: title, description, status, labels, and its dependencies and sub-tasks, each with title, status and assignee.",
               "inputSchema": schema(json!({"task_id": task_id}), &[])}),
        json!({"name": "get_comments", "description": "Read a task's comments, newest first. Page back with `before` (the id of the oldest comment you have).",
               "inputSchema": schema(json!({"task_id": task_id, "before": {"type": "string"}, "before_ms": {"type": "integer"}, "limit": {"type": "integer", "maximum": 50}}), &[])}),
        json!({"name": "search", "description": "Search earlier work: tasks, comments, documents and result file names. Every word must appear (as the start of a word), so use two or three words. Read a hit with get_task, get_comments or read_knowledge. Result files of other tasks are named but cannot be opened.",
               "inputSchema": schema(json!({"query": {"type": "string"}}), &["query"])}),
        json!({"name": "comment", "description": "Post a comment to a task's thread.",
               "inputSchema": schema(json!({"body": {"type": "string"}, "task_id": task_id}), &["body"])}),
        json!({"name": "set_status", "description": "Set a task's status: in_progress, in_review, done or blocked.",
               "inputSchema": schema(json!({"status": {"type": "string", "enum": ["in_progress", "in_review", "done", "blocked"]}, "task_id": task_id}), &["status"])}),
        json!({"name": "take_over", "description": "Make this finished task yours and reopen it. Only when the person who mentioned you asks for further work you should do; to answer a question, just reply. You get a new run with working rights; end this one after the call.",
               "inputSchema": schema(json!({}), &[])}),
        json!({"name": "set_title", "description": "Give a task a short title that says what it is about (one line, at most 120 characters).",
               "inputSchema": schema(json!({"title": {"type": "string"}, "task_id": task_id}), &["title"])}),
        json!({"name": "create_subtask", "description": "Delegate: create a sub-task of this run's task, optionally assigned to another agent by name. You are woken when all sub-tasks are finished.",
               "inputSchema": schema(json!({"title": {"type": "string"}, "description": {"type": "string"}, "assignee": {"type": "string", "description": "Agent name"}, "person": {"type": "string", "description": "A person (member name) instead of an agent"}, "department": {"type": "string", "description": "Hand the sub-task to another department (its name): it lands in that department's inbox, so name no assignee"}, "depends_on": {"type": "array", "items": {"type": "string"}}}), &["title"])}),
        json!({"name": "ask_human", "description": "Ask a person a question you cannot answer yourself. Depending on your settings either this run ends and you are woken with the answer, or you record an assumption and continue. If a few clear answers are possible, give them as options: the person then answers with one click (or writes something else).",
               "inputSchema": schema(json!({"question": {"type": "string"},
                   "options": {"type": "array", "minItems": 2, "maxItems": 4, "items": {"type": "object", "properties": {
                       "label": {"type": "string", "maxLength": MAX_LABEL, "description": "The answer itself, short and without @mentions"},
                       "consequence": {"type": "string", "maxLength": MAX_CONSEQUENCE, "description": "What picking it leads to, in one sentence"}},
                       "required": ["label"]}},
                   "recommended": {"type": "integer", "minimum": 0, "description": "Required with options: the index (from 0) of the one you recommend"}}), &["question"])}),
        json!({"name": "propose_agent_change", "description": "Propose a new AGENT.md for an agent (yourself or one reporting to you). Applied directly only if you may edit agents and it does not widen your own permissions; otherwise a person decides. A name no agent has yet proposes a new agent: a person always decides, it starts in your department, and it gets no permission, secret or connector you lack. Its `permission_mode` (manual < auto < bypass, auto when left out) may not be looser than yours: if you are `manual`, write `permission_mode: manual`.",
               "inputSchema": schema(json!({"agent": {"type": "string", "description": "Agent name (an existing one, or a new one for a new agent)"}, "agent_md": {"type": "string"}, "reason": {"type": "string"}}), &["agent", "agent_md", "reason"])}),
        json!({"name": "approve", "description": "Permission prompts of the claude CLI (internal; not for agents).",
               "inputSchema": {"type": "object", "properties": {"tool_name": {"type": "string"}, "input": {"type": "object"}}, "additionalProperties": true}}),
        json!({"name": "pre_tool_use", "description": "Hands a person's decision back to the claude CLI (internal; not for agents).",
               "inputSchema": {"type": "object", "properties": {"tool_name": {"type": "string"}, "tool_input": {"type": "string"}}, "additionalProperties": true}}),
        json!({"name": "permission_denied", "description": "Turns a block by auto mode into a card for a person (internal; not for agents).",
               "inputSchema": {"type": "object", "properties": {"tool_name": {"type": "string"}, "tool_input": {"type": "string"}, "reason": {"type": "string"}}, "additionalProperties": true}}),
        json!({"name": "report", "description": "Set the short report posted to the task thread when this run ends (instead of your last message).",
               "inputSchema": schema(json!({"text": {"type": "string"}}), &["text"])}),
        json!({"name": "propose_plan", "description": "Managers in projects with plan approval, and anyone handing work to another department: propose all sub-tasks of this task at once. A person approves or rejects the plan; this run ends and you are woken with the decision. On approval the sub-tasks are created and assigned.",
               "inputSchema": schema(json!({"summary": {"type": "string", "description": "What the plan achieves and why this split"},
                   "steps": {"type": "array", "minItems": 1, "maxItems": 30, "items": {"type": "object", "properties": {
                       "title": {"type": "string"}, "description": {"type": "string"}, "assignee": {"type": "string", "description": "Agent name"},
                       "person": {"type": "string", "description": "A person (member name) instead of an agent"},
                       "department": {"type": "string", "description": "Another department's name: the step lands in its inbox"},
                       "after": {"type": "array", "items": {"type": "integer"}, "description": "Indexes of earlier steps this one waits for"}},
                       "required": ["title"]}}}), &["summary", "steps"])}),
        json!({"name": "send_mail", "description": "Write an e-mail. It is saved as a draft and goes out only when a person sends it; you are not told the outcome, so do not wait for it.",
               "inputSchema": schema(json!({"to": {"type": "array", "items": {"type": "string"}, "minItems": 1}, "subject": {"type": "string"}, "body": {"type": "string"}}), &["to", "subject", "body"])}),
        json!({"name": "request_approval", "description": "Ask the company's approval gate for something risky (e.g. elevated server access). This run ends; you are woken when the gate decides, then read the outcome and any short-lived credential with get_approval.",
               "inputSchema": schema(json!({"action": {"type": "string", "description": "What you need, e.g. ssh:backup-host"}, "detail": {"type": "string", "description": "What you will do with it and why"}, "gate": {"type": "string", "description": "Only if the company has several gates"}}), &["action", "detail"])}),
        json!({"name": "get_approval", "description": "The state of your approval request, with its credential once approved (until it expires).",
               "inputSchema": schema(json!({"request_id": {"type": "string"}}), &[])}),
        json!({"name": "request_sudo", "description": "Run one command as root on this Mac (Homebrew as its own user). An admin sees the exact command and decides; the call waits for that and for the command, and returns its output. If nobody decides in time, this run ends and you are woken with the decision; then make exactly the same call again. Each yes is for one run of the command, in your working directory, for at most 10 minutes. It does not see your environment. Put anything longer than one line into a script in your task folder.",
               "inputSchema": schema(json!({"command": {"type": "string", "description": "One line of plain ASCII, run with /bin/sh. A line starting with brew runs as admin, anything else as root, so do not write sudo."},
                   "reason": {"type": "string", "description": "Why it is needed, for the person deciding (one short line)"}}), &["command", "reason"])}),
        json!({"name": "server_read", "description": "Read from one of your servers: unit-status, unit-logs, failed-units, journal-errors, disk, memory, ports, upgradable, routines (the commands you may run for free). Free.",
               "inputSchema": schema(json!({"target": {"type": "string", "description": "One of your servers"}, "name": {"type": "string", "description": "Which read"},
                   "args": {"type": "object", "additionalProperties": {"type": "string"}, "description": "unit (one of the server's units) for unit-status and unit-logs; since (15m, 1h or 24h) for unit-logs and journal-errors"}}), &["target", "name"])}),
        json!({"name": "server_run", "description": "Change something on one of your servers. `routine` runs a listed command for free. Otherwise the owner sees the exact `command` or `script` and decides. Use a script for planned changes of more than one step.",
               "inputSchema": schema(json!({"target": {"type": "string", "description": "One of your servers"},
                   "command": {"type": "string", "description": "One command line, run as root"},
                   "script": {"type": "string", "description": "A bash script, run as root (at most 64 KiB of printable ASCII, tabs and newlines; no secrets)"},
                   "routine": {"type": "string", "description": "The name of a routine command (see the read `routines`)"},
                   "reason": {"type": "string", "description": "Why, for the owner (required with command or script)"}}), &["target"])}),
        json!({"name": "server_session", "description": "A temporary user with full sudo (in effect root) on one of your servers, for debugging when the steps are not known in advance. The owner decides. For planned changes use server_run with a script. Once approved, run each command as ssh -F '<config>' <server> '<command>' (the exact line comes with the answer); there is no interactive shell.",
               "inputSchema": schema(json!({"target": {"type": "string", "description": "One of your servers"},
                   "minutes": {"type": "integer", "minimum": 1, "maximum": 120, "description": "How long (default 30)"},
                   "reason": {"type": "string", "description": "What you will look into and why, for the owner"}}), &["target", "reason"])}),
        json!({"name": "list_inbox", "description": "Department leads: the tasks waiting in your department's inbox for someone to assign them.",
               "inputSchema": schema(json!({}), &[])}),
        json!({"name": "triage", "description": "Department leads: give a task from your department's inbox to an agent or a person of your department, optionally in one of its projects.",
               "inputSchema": schema(json!({"task_id": task_id, "assignee": {"type": "string", "description": "Agent name"}, "person": {"type": "string", "description": "A person (member name) instead of an agent"}, "project": {"type": "string", "description": "Project name"}}), &[])}),
        json!({"name": "read_knowledge", "description": "Read the company's documents (wiki). With `id` or `title`: the page, its revision and open passage comments. With `query`: matching pages. With neither: all page titles.",
               "inputSchema": schema(json!({"id": {"type": "string"}, "title": {"type": "string"}, "query": {"type": "string"}}), &[])}),
        json!({"name": "write_knowledge", "description": "Create or update a document. A new page belongs to this task's project (or the company if the task has none) and is attached to this task. To update, pass `base_revision` from read_knowledge; if someone changed the page meanwhile, read it again and merge.",
               "inputSchema": schema(json!({"title": {"type": "string"}, "body": {"type": "string", "description": "Markdown"}, "base_revision": {"type": "integer"}, "id": {"type": "string", "description": "Update this page (allows renaming it to `title`)"}}), &["title", "body"])}),
    ]
}

pub async fn list_tools(State(st): State<Arc<WorkerState>>, caller: RunCaller) -> ApiResult<Json<Value>> {
    let servers = if caller.may_use_servers() {
        let agent = caller.agent_id.clone();
        db(&st, move |c| Ok(super::hypergate::servers(c, &agent)?)).await?
    } else {
        vec![]
    };
    let offered = |name: &str| match name {
        "request_sudo" => caller.sudo_runner().is_some(),
        "server_read" | "server_run" => !servers.is_empty(),
        "server_session" => !servers.is_empty() && caller.runner.is_none(),
        "take_over" => caller.takes_over,
        n => !caller.chat || CHAT_TOOLS.contains(&n),
    };
    let mut list: Vec<Value> = tools()
        .into_iter()
        .filter(|t| t["name"].as_str().is_some_and(offered))
        .collect();
    // The agent learns its servers here: its frontmatter is not in its prompt.
    for t in list
        .iter_mut()
        .filter(|t| t["name"].as_str().is_some_and(|n| n.starts_with("server_")))
    {
        t["inputSchema"]["properties"]["target"]["enum"] = json!(servers);
    }
    Ok(Json(json!(list)))
}

#[derive(Deserialize)]
pub struct CallBody {
    name: String,
    #[serde(default)]
    arguments: Value,
}

/// MCP tool results: text content, `isError` for failures the agent should read and handle.
pub async fn call_tool(State(st): State<Arc<WorkerState>>, caller: RunCaller, Json(b): Json<CallBody>) -> Json<Value> {
    let res = dispatch(&st, &caller, &b.name, b.arguments).await;
    // The CLI parses the permission tool's answer as a decision: errors must still be a decision.
    let res = match (b.name.as_str(), res) {
        ("approve", Err(e)) => {
            tracing::error!("permission prompt failed: {e:?}");
            Ok(json!(
                json!({"behavior": "deny", "message": "HyperHQ could not record this request; do not retry it now."})
                    .to_string()
            ))
        }
        (_, r) => r,
    };
    // A result that `mcp-stdio` confirms once the CLI has it (see `sudo`).
    let mut ack = Value::Null;
    let res = match (b.name.as_str(), res) {
        (
            "request_sudo" | "server_read" | "server_run" | "server_session" | "get_approval",
            Ok(Value::Object(mut v)),
        ) => {
            ack = v.remove("ack").unwrap_or_default();
            Ok(v.remove("text").unwrap_or_default())
        }
        (_, r) => r,
    };
    let (text, is_error) = match res {
        Ok(v) => (if let Value::String(s) = v { s } else { v.to_string() }, false),
        Err(ApiError::BadRequest(m))
        | Err(ApiError::NotFound(m))
        | Err(ApiError::Conflict(m))
        | Err(ApiError::TooLarge(m))
        | Err(ApiError::TooManyRequests(m, _)) => (m, true),
        Err(ApiError::Forbidden) => ("Not allowed for this agent.".to_owned(), true),
        Err(ApiError::Unauthorized) => ("This run is not active any more.".to_owned(), true),
        Err(ApiError::Internal(e)) => {
            tracing::error!(tool = %b.name, "tool failed: {e:#}");
            ("HyperHQ had an internal error; try again later.".to_owned(), true)
        }
    };
    let mut out = json!({ "content": [{ "type": "text", "text": text }], "isError": is_error });
    if !ack.is_null() {
        out["_meta"] = json!({ crate::mcp_stdio::ACK: ack });
    }
    Json(out)
}

#[derive(Deserialize)]
pub struct AckBody {
    id: String,
}

/// `mcp-stdio` handed a result to the CLI.
pub async fn confirm_result(
    State(st): State<Arc<WorkerState>>,
    caller: RunCaller,
    Json(b): Json<AckBody>,
) -> ApiResult<axum::http::StatusCode> {
    db(&st, move |c| {
        super::sudo::confirm(c, &caller, &b.id)?;
        Ok(super::hypergate::delivered(
            c,
            &caller.agent_id,
            &caller.task_id,
            &b.id,
        )?)
    })
    .await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.trim().is_empty())
}

fn required(args: &Value, key: &str) -> ApiResult<String> {
    arg_str(args, key).ok_or_else(|| ApiError::BadRequest(format!("`{key}` is required")))
}

/// Agents may change their run's task, its sub-tasks and tasks they created.
fn may_write(c: &Connection, caller: &RunCaller, task: &store::Task) -> ApiResult<()> {
    let created_by: Option<String> = c
        .query_row(
            "SELECT created_by_id FROM tasks WHERE id=?1 AND created_by_kind='agent'",
            [&task.id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if caller.mentioned {
        return Err(ApiError::Forbidden);
    }
    if caller.reviewing && task.id == caller.task_id {
        return Ok(());
    }
    let ok = task.id == caller.task_id
        || task.parent_task_id.as_deref() == Some(caller.task_id.as_str())
        || created_by.as_deref() == Some(caller.agent_id.as_str());
    if ok { Ok(()) } else { Err(ApiError::Forbidden) }
}

async fn writable_task(st: &WorkerState, caller: &RunCaller, task_id: String) -> ApiResult<store::Task> {
    let caller = caller.clone();
    db(st, move |c| {
        let task = task_or_404(c, &task_id)?;
        may_write(c, &caller, &task)?;
        Ok(task)
    })
    .await
}

/// Tasks linked to `task` with what an agent needs to judge them: title, status, assignee's name.
fn linked_tasks(c: &Connection, filter: &str, task: &str) -> anyhow::Result<Vec<Value>> {
    let mut st = c.prepare(&format!(
        "SELECT t.id, t.title, t.status, COALESCE(a.name, m.name) FROM tasks t
         LEFT JOIN agents a ON a.id=t.assignee_agent_id LEFT JOIN members m ON m.user_id=t.assignee_user_id
         WHERE {filter} ORDER BY t.created_ms"
    ))?;
    let rows = st.query_map([task], |r| {
        Ok(json!({"id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?,
                  "status": r.get::<_, String>(2)?, "assignee": r.get::<_, Option<String>>(3)?}))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

async fn dispatch(st: &WorkerState, caller: &RunCaller, name: &str, args: Value) -> ApiResult<Value> {
    // The hooks answer for the CLI, not the agent: in a chat they pass nothing and file nothing.
    if caller.chat && matches!(name, "pre_tool_use" | "permission_denied") {
        return Ok(json!({}));
    }
    if caller.chat && !CHAT_TOOLS.contains(&name) {
        return Err(ApiError::BadRequest(
            "Not available in a chat. If this needs doing, suggest that the person turns the chat into a task.".into(),
        ));
    }
    if caller.chat && name == "approve" {
        let m =
            "This is a live chat: ask the person here whether to do it; actions that need approval belong in a task.";
        return Ok(json!(json!({"behavior": "deny", "message": m}).to_string()));
    }
    let task_id = arg_str(&args, "task_id").unwrap_or_else(|| caller.task_id.clone());
    match name {
        "request_sudo" => {
            if caller.reviewing || caller.triaging {
                return Err(ApiError::BadRequest(
                    "This task is not yours to work on, so you cannot run root commands here; ask its assignee or a \
                     person in a comment instead."
                        .into(),
                ));
            }
            let runner = caller
                .sudo_runner()
                .ok_or_else(|| ApiError::BadRequest("Only runs on a Mac that work on a task can use this.".into()))?;
            let (command, reason) = (required(&args, "command")?, required(&args, "reason")?);
            super::sudo::request(st, caller, runner, command, reason).await
        }
        "get_task" => {
            let actor = caller.actor();
            db(st, move |c| {
                let task = api::seen_task(c, &actor, &task_id)?;
                let deps = linked_tasks(
                    c,
                    "t.id IN (SELECT depends_on FROM task_deps WHERE task_id=?1)",
                    &task_id,
                )?;
                let children = linked_tasks(c, "t.parent_task_id=?1", &task_id)?;
                let documents = api::seen_documents(&actor, documents::attached(c, &task_id)?);
                Ok(json!({ "task": task, "depends_on": deps, "children": children, "documents": documents }))
            })
            .await
        }
        "search" => {
            let query = required(&args, "query")?;
            let caller = caller.clone();
            db(st, move |c| {
                // The run's own thread would fill the hits; a chat has no task of its own.
                let own = (!caller.chat).then_some(caller.task_id.as_str());
                let project = match own {
                    Some(id) => task_or_404(c, id)?.project_id,
                    None => None,
                };
                let actor = caller.actor();
                // A hit carries page text: documents must be on here and in the page's own project.
                let here = api::documents_on(c, project.as_deref()).is_ok();
                let mut hits = super::search::query(c, &query, own, |o| {
                    visible(&actor, o)
                        && match *o {
                            Object::Document { project } => here && api::documents_on(c, project).is_ok(),
                            _ => true,
                        }
                })?;
                // The highlight marks are for the UI.
                let all = [
                    &mut hits.tasks,
                    &mut hits.comments,
                    &mut hits.documents,
                    &mut hits.results,
                ];
                for hit in all.into_iter().flatten() {
                    let (start, end) = super::search::MARK;
                    hit.snippet = hit.snippet.replace(start, "").replace(end, "");
                }
                Ok(json!(hits))
            })
            .await
        }
        "read_knowledge" => {
            let caller = caller.clone();
            db(st, move |c| {
                // A chat has no task: its agent reads company-wide pages by title, any page by id.
                let project = if caller.chat { None } else { task_or_404(c, &caller.task_id)?.project_id };
                api::documents_on(c, project.as_deref())?;
                let actor = caller.actor();
                let doc = match (arg_str(&args, "id"), arg_str(&args, "title")) {
                    (Some(id), _) => Some(api::document_or_404(c, &id)?),
                    // The task's project first, then the company-wide page of that title.
                    (None, Some(t)) => Some(
                        match documents::by_title(c, project.as_deref(), &t)? {
                            Some(d) => d,
                            None => documents::by_title(c, None, &t)?
                                .ok_or_else(|| ApiError::NotFound(format!("no document titled {t:?}")))?,
                        },
                    ),
                    (None, None) => None,
                };
                if let Some(d) = doc {
                    let project = d.project_id.as_deref();
                    api::see(&actor, &Object::Document { project })?;
                    // The page's own project decides whether documents are on there.
                    api::documents_on(c, d.project_id.as_deref())?;
                    let open: Vec<Value> = documents::comments(c, &d.id)?
                        .into_iter()
                        .filter(|cm| cm.resolved_ms.is_none())
                        .map(|cm| json!({"quote": cm.quote, "comment": cm.body, "outdated": !d.body.contains(&cm.quote)}))
                        .collect();
                    return Ok(json!({"id": d.id, "title": d.title, "project_id": d.project_id,
                                     "revision": d.revision, "body": d.body, "open_comments": open}));
                }
                let pages = match arg_str(&args, "query") {
                    Some(q) => documents::search(c, &q, 30)?,
                    None => documents::list(c)?,
                };
                Ok(json!(api::seen_documents(&actor, pages)))
            })
            .await
        }
        "write_knowledge" => {
            let caller = caller.clone();
            let title = required(&args, "title")?;
            let body = args.get("body").and_then(Value::as_str).unwrap_or_default().to_owned();
            let base = args.get("base_revision").and_then(Value::as_i64);
            db(st, move |c| {
                if caller.mentioned {
                    return Err(ApiError::Forbidden);
                }
                let project = task_or_404(c, &caller.task_id)?.project_id;
                // As for reading: documents switched off in the task's project stay off, whichever
                // page the title leads to.
                api::documents_on(c, project.as_deref())?;
                // Found the way read_knowledge finds it: the project's page, else the company's.
                let existing = match arg_str(&args, "id") {
                    Some(id) => Some(api::document_or_404(c, &id)?),
                    None => match documents::by_title(c, project.as_deref(), &title)? {
                        Some(d) => Some(d),
                        None if project.is_some() => documents::by_title(c, None, &title)?,
                        None => None,
                    },
                };
                if existing.is_none() && base.is_some() {
                    return Err(ApiError::NotFound(format!(
                        "no page titled {title:?} to update; leave out base_revision to create it"
                    )));
                }
                let who = Who {
                    kind: "agent",
                    id: &caller.agent_id,
                };
                let tx = c.transaction()?;
                let d = match existing {
                    Some(d) => {
                        // Agents write only their task's project pages and company-wide pages.
                        if d.project_id.is_some() && d.project_id != project {
                            return Err(ApiError::Forbidden);
                        }
                        api::documents_on(&tx, d.project_id.as_deref())?;
                        let base = base.ok_or_else(|| {
                            ApiError::BadRequest(format!(
                                "{:?} exists (revision {}): read it and pass base_revision to change it",
                                d.title, d.revision
                            ))
                        })?;
                        let d = documents::update(&tx, &d.id, Some(&title), &body, base, who)?;
                        audit::record(&tx, who, "document.update", &d.id, &json!({"revision": d.revision}))?;
                        d
                    }
                    None => {
                        api::documents_on(&tx, project.as_deref())?;
                        let d = documents::create(&tx, project.as_deref(), &title, &body, who)?;
                        documents::attach(&tx, &caller.task_id, &d.id)?;
                        audit::record(&tx, who, "document.create", &d.id, &json!({"title": d.title}))?;
                        d
                    }
                };
                tx.commit()?;
                Ok(json!({"id": d.id, "title": d.title, "revision": d.revision}))
            })
            .await
        }
        "get_comments" => {
            let before_ms = args.get("before_ms").and_then(Value::as_i64).unwrap_or(i64::MAX);
            let before_id = arg_str(&args, "before");
            let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(20).clamp(1, 50);
            let actor = caller.actor();
            db(st, move |c| {
                api::seen_task(c, &actor, &task_id)?;
                // A comment id is an exact cursor: comments in the same millisecond are not skipped.
                let (before, id) = match before_id {
                    Some(id) => {
                        let ms: i64 = c
                            .query_row(
                                "SELECT created_ms FROM comments WHERE id=?1 AND task_id=?2",
                                params![id, task_id],
                                |r| r.get(0),
                            )
                            .optional()?
                            .ok_or_else(|| ApiError::NotFound(format!("comment {id} on this task")))?;
                        (ms, id)
                    }
                    None => (before_ms, String::new()),
                };
                let mut q = c.prepare(
                    "SELECT id, author_kind, author_id, body, created_ms FROM comments
                     WHERE task_id=?1 AND (created_ms<?2 OR (created_ms=?2 AND id<?3))
                     ORDER BY created_ms DESC, id DESC LIMIT ?4",
                )?;
                let rows: Vec<Value> = q
                    .query_map(params![task_id, before, id, limit], |r| {
                        Ok(
                            json!({"id": r.get::<_, String>(0)?, "author_kind": r.get::<_, String>(1)?,
                                  "author_id": r.get::<_, Option<String>>(2)?, "body": r.get::<_, String>(3)?,
                                  "created_ms": r.get::<_, i64>(4)?}),
                        )
                    })?
                    .collect::<Result<_, _>>()?;
                Ok(json!(rows))
            })
            .await
        }
        "comment" => {
            let body = required(&args, "body")?;
            // A mentioned agent answers in the thread it was mentioned in, and nowhere else.
            let task = if caller.mentioned && task_id == caller.task_id {
                let t = task_id.clone();
                db(st, move |c| task_or_404(c, &t)).await?
            } else {
                writable_task(st, caller, task_id).await?
            };
            let c = api::comment_as(st, caller.actor(), task.id, body).await?;
            Ok(json!({ "comment_id": c.id }))
        }
        "set_status" => {
            if caller.triaging {
                return Err(ApiError::BadRequest(
                    "You lead this hand-over: give the task to someone with triage, or ask_human.".into(),
                ));
            }
            let status = required(&args, "status")?;
            // A reviewer sends work back with `open`, which wakes the assignee.
            let back = caller.reviewing && status == "open";
            if !back && !matches!(status.as_str(), "in_progress" | "in_review" | "done" | "blocked") {
                return Err(ApiError::BadRequest(
                    "agents may set in_progress, in_review, done or blocked (reviewers also open)".into(),
                ));
            }
            let task = writable_task(st, caller, task_id).await?;
            let done = status == "done";
            // A parent set to done is never woken when its sub-tasks finish (`children_done`),
            // so their results would go unread. People may still close it by hand.
            if done {
                let id = task.id.clone();
                let open: i64 = db(st, move |c| {
                    Ok(c.query_row(
                        "SELECT COUNT(*) FROM tasks WHERE parent_task_id=?1 AND status NOT IN ('done', 'cancelled')",
                        [&id],
                        |r| r.get(0),
                    )?)
                })
                .await?;
                if open > 0 {
                    return Err(ApiError::BadRequest(format!(
                        "This task still has {open} open sub-task(s) (get_task lists them), so it cannot be done yet. \
                         End this run without a status: you are woken when they are all finished, and set it to done then."
                    )));
                }
            }
            let u = TaskUpdate {
                status: Some(status),
                ..Default::default()
            };
            let t = api::update_task_as(st, caller.actor(), task.id, u).await?;
            // The review gate turned `done` into `in_review`: without a note agents read that as a failure.
            if done && t.status == "in_review" {
                let note = "Your work is done: the task went to review, where its reviewer (an agent or a person) \
                            decides. Nothing more to do.";
                return Ok(json!({ "status": t.status, "note": note }));
            }
            Ok(json!({ "status": t.status }))
        }
        "take_over" => {
            if !caller.takes_over {
                return Err(ApiError::BadRequest(
                    "take_over is only for a person's mention on a finished task.".into(),
                ));
            }
            let u = TaskUpdate {
                assignee_agent_id: Some(caller.agent_id.clone()),
                status: Some("open".into()),
                take_over: true,
                ..Default::default()
            };
            api::update_task_as(st, caller.actor(), caller.task_id.clone(), u).await?;
            Ok(json!(
                "The task is yours and open again; a new run starts for it. End this run now."
            ))
        }
        "set_title" => {
            let title = required(&args, "title")?.trim().to_owned();
            if title.contains('\n') || title.chars().count() > 120 {
                return Err(ApiError::BadRequest(
                    "a title is one line of at most 120 characters".into(),
                ));
            }
            let task = writable_task(st, caller, task_id).await?;
            let u = TaskUpdate {
                title: Some(title),
                ..Default::default()
            };
            let t = api::update_task_as(st, caller.actor(), task.id, u).await?;
            Ok(json!({ "title": t.title }))
        }
        "create_subtask" => {
            if caller.mentioned {
                return Err(ApiError::Forbidden);
            }
            if plan_required(st, caller).await? {
                return Err(ApiError::BadRequest(
                    "Sub-tasks in this project need a person's approval: put them all into one propose_plan call."
                        .into(),
                ));
            }
            let title = required(&args, "title")?;
            let parent_id = caller.task_id.clone();
            let assignee_name = arg_str(&args, "assignee");
            let person_name = arg_str(&args, "person");
            let department_name = arg_str(&args, "department");
            let (parent, assignee, person, department) = db(st, move |c| {
                let parent = task_or_404(c, &parent_id)?;
                let department = department_name.map(|n| department_named(c, &n)).transpose()?;
                // Work for another department spends its budget: with plan approval a person sees it
                // first, whoever the agent is (org model spec §4).
                if department.as_ref().is_some_and(|d| *d != parent.department_id)
                    && domain::is_on(c, "plan_approval", parent.project_id.as_deref())?
                {
                    return Err(ApiError::BadRequest(
                        "Handing work to another department needs a person's approval: put it into a propose_plan step with `department`.".into(),
                    ));
                }
                let assignee = match assignee_name {
                    Some(n) => Some(
                        c.query_row("SELECT id FROM agents WHERE name=?1", [&n], |r| r.get::<_, String>(0))
                            .optional()?
                            .ok_or_else(|| ApiError::BadRequest(format!("no agent named {n:?}")))?,
                    ),
                    None => None,
                };
                let person = match person_name {
                    Some(n) => Some(
                        c.query_row("SELECT user_id FROM members WHERE name=?1 OR user_id=?1", [&n], |r| {
                            r.get::<_, String>(0)
                        })
                        .optional()?
                        .ok_or_else(|| ApiError::BadRequest(format!("no member named {n:?}")))?,
                    ),
                    None => None,
                };
                Ok((parent, assignee, person, department))
            })
            .await?;
            let depends_on = args
                .get("depends_on")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let n = NewTask {
                title,
                description: arg_str(&args, "description").unwrap_or_default(),
                assignee_agent_id: assignee,
                assignee_user_id: person,
                project_id: parent.project_id.clone(),
                department_id: department,
                goal_id: parent.goal_id.clone(),
                parent_task_id: Some(parent.id.clone()),
                depends_on,
                ..Default::default()
            };
            let t = api::create_task_as(st, caller.actor(), n).await?;
            Ok(json!({ "task_id": t.id }))
        }
        "list_inbox" => {
            let actor = caller.actor();
            db(st, move |c| {
                let d = led_department(c, &actor.id)?;
                let mut q = c.prepare(
                    "SELECT id, title FROM tasks WHERE department_id=?1 AND triage=1
                       AND status NOT IN ('done', 'cancelled') ORDER BY created_ms",
                )?;
                let mut rows: Vec<Value> = q
                    .query_map([d], |r| {
                        Ok(json!({"task_id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?}))
                    })?
                    .collect::<Result<_, _>>()?;
                rows.retain(|r| api::seen_task(c, &actor, r["task_id"].as_str().unwrap_or_default()).is_ok());
                Ok(json!(rows))
            })
            .await
        }
        "triage" => {
            let (agent, tid) = (caller.agent_id.clone(), task_id);
            let (assignee, person, project) = (
                arg_str(&args, "assignee"),
                arg_str(&args, "person"),
                arg_str(&args, "project"),
            );
            if assignee.is_some() == person.is_some() {
                return Err(ApiError::BadRequest("name an assignee or a person".into()));
            }
            let t2 = tid.clone();
            let u = db(st, move |c| {
                let d = led_department(c, &agent)?;
                let task = task_or_404(c, &t2)?;
                // The lead's write right ends at its own department's untriaged cards.
                if task.department_id != d || !task.triage {
                    return Err(ApiError::Forbidden);
                }
                let find = |sql: &str, name: &str, what: &str| -> ApiResult<String> {
                    c.query_row(sql, params![name, d], |r| r.get(0))
                        .optional()?
                        .ok_or_else(|| ApiError::BadRequest(format!("no {what} named {name:?} in your department")))
                };
                Ok(TaskUpdate {
                    assignee_agent_id: assignee
                        .map(|n| find("SELECT id FROM agents WHERE name=?1 AND department_id=?2", &n, "agent"))
                        .transpose()?,
                    assignee_user_id: person
                        .map(|n| {
                            let sql =
                                "SELECT m.user_id FROM members m JOIN department_members dm ON dm.user_id=m.user_id
                                       WHERE (m.name=?1 OR m.user_id=?1) AND dm.department_id=?2";
                            find(sql, &n, "member")
                        })
                        .transpose()?,
                    project_id: project
                        .map(|n| {
                            find(
                                "SELECT id FROM projects WHERE name=?1 AND department_id=?2",
                                &n,
                                "project",
                            )
                        })
                        .transpose()?,
                    ..Default::default()
                })
            })
            .await?;
            api::update_task_as(st, caller.actor(), tid, u).await?;
            Ok(json!("Assigned. It left the inbox."))
        }
        "report" => {
            let text = required(&args, "text")?;
            let run = caller.run_id.clone();
            db(st, move |c| {
                c.execute("UPDATE runs SET agent_report=?2 WHERE id=?1", params![run, text])?;
                Ok(())
            })
            .await?;
            Ok(json!("Report saved; it is posted when this run ends."))
        }
        "ask_human" => {
            let question = required(&args, "question")?;
            let choices = choices_arg(&args).map_err(ApiError::BadRequest)?;
            ask_human(st, caller, question, choices).await
        }
        "approve" => super::approvals::approve(st, caller, args).await,
        "pre_tool_use" => super::approvals::pre_tool_use(st, caller, args).await,
        "permission_denied" => super::approvals::permission_denied(st, caller, args).await,
        "propose_plan" => propose_plan(st, caller, args).await,
        "request_approval" => request_approval(st, caller, args).await,
        "server_read" => {
            let fields = super::hypergate::read_fields(&args)?;
            super::hypergate::request(st, caller, required(&args, "target")?, fields).await
        }
        "server_run" => {
            let fields = super::hypergate::run_fields(&args)?;
            super::hypergate::request(st, caller, required(&args, "target")?, fields).await
        }
        "server_session" => {
            let fields = super::hypergate::session_fields(&args)?;
            super::hypergate::request(st, caller, required(&args, "target")?, fields).await
        }
        "get_approval" => {
            let c2 = caller.clone();
            let vault = st.sched.vault().cloned();
            let private = st.sched.run_private_dir(&caller.run_id);
            let wanted = arg_str(&args, "request_id");
            db(st, move |c| {
                api::seen_task(c, &c2.actor(), &c2.task_id)?;
                // Without an id: this agent's latest request on this task.
                let req = match wanted {
                    Some(id) => super::gates::get_request(c, &id)?,
                    None => c
                        .query_row(
                            "SELECT id FROM gate_requests WHERE agent_id=?1 AND task_id=?2 ORDER BY created_ms DESC LIMIT 1",
                            params![c2.agent_id, c2.task_id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                        .map(|id| super::gates::get_request(c, &id))
                        .transpose()?
                        .flatten(),
                }
                .filter(|r| r.agent_id == c2.agent_id && r.task_id == c2.task_id)
                .ok_or_else(|| ApiError::NotFound("no such approval request of yours on this task".into()))?;
                let mut out = json!({"request_id": req.id, "action": req.action, "state": req.state, "reason": req.reason});
                // HyperGate's output stays out of `Request`, so the list for people does not carry it.
                let result: Option<String> =
                    c.query_row("SELECT result FROM gate_requests WHERE id=?1", [&req.id], |r| r.get(0))?;
                // Cleared (`hypergate::delivered`) once `mcp-stdio` confirms the CLI has it.
                let mut ack = Value::Null;
                if let Some(r) = result {
                    out["result"] = serde_json::from_str(&r).map_err(anyhow::Error::from)?;
                    ack = json!(req.id);
                }
                let live = req.expires_ms.is_some_and(|e| e > crate::db::now_ms());
                // A session hands out an ssh line; its credential is no file of its own.
                // The same runs as `server_session` (the target is checked by `session_ssh`).
                let on_server = (c2.runner.is_none() && c2.may_use_servers()).then_some(private.as_path());
                if let Some(s) = super::hypergate::session_answer(c, vault.as_deref(), &req, on_server, c2.actor().who()) {
                    out["session"] = s;
                } else if req.state == "approved" && live
                    && let Some(v) = vault.as_deref()
                    && let Some(cred) = v.read(c, &super::gates::credential_secret(&req.id), c2.actor().who())?
                {
                    // Into a file only this run can read: tool results are kept in the run's
                    // protocol, which people with read access see.
                    use std::io::Write;
                    use std::os::unix::fs::OpenOptionsExt;
                    let file = private.join(format!("gate-{}", req.id));
                    {
                        use std::os::unix::fs::DirBuilderExt;
                        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&private).map_err(anyhow::Error::from)?;
                    }
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .mode(0o600)
                        .custom_flags(nix::libc::O_NOFOLLOW)
                        .open(&file)
                        .and_then(|mut f| f.write_all(cred.as_bytes()))
                        .map_err(anyhow::Error::from)?;
                    out["credential"] = json!({"kind": req.credential_kind, "file": file, "expires_ms": req.expires_ms,
                                               "note": "Read it from the file when you need it; never print it."});
                }
                Ok(json!({"text": out, "ack": ack}))
            })
            .await
        }
        "send_mail" => {
            if caller.mentioned {
                return Err(ApiError::Forbidden);
            }
            let to: Vec<String> = args
                .get("to")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            let subject = required(&args, "subject")?;
            let body = args.get("body").and_then(Value::as_str).unwrap_or_default().to_owned();
            let c2 = caller.clone();
            db(st, move |c| {
                let tx = c.transaction()?;
                let m = super::mail::draft(&tx, &c2.task_id, &c2.agent_id, &to, &subject, &body)
                    .map_err(|e| ApiError::BadRequest(format!("{e:#}")))?;
                let note = format!("Mail draft to {}: {}", m.to.join(", "), m.subject);
                store::insert_comment(&tx, &c2.task_id, "agent", Some(&c2.agent_id), &note)?;
                store::upsert_inbox_ref(
                    &tx,
                    "mail",
                    Some(&c2.task_id),
                    Some(&c2.run_id),
                    Some(&m.id),
                    &format!(
                        "{} wants to send a mail to {}: {}",
                        c2.agent_name,
                        m.to.join(", "),
                        m.subject
                    ),
                )?;
                audit::record(&tx, c2.actor().who(), "mail.draft", &m.id, &json!({"to": m.to}))?;
                tx.commit()?;
                Ok(json!(
                    "Saved as a draft. A person decides whether it is sent; carry on without waiting."
                ))
            })
            .await
        }
        "propose_agent_change" => propose_agent_change(st, caller, args).await,
        other => Err(ApiError::BadRequest(format!("unknown tool {other:?}"))),
    }
}

fn department_named(c: &Connection, name: &str) -> ApiResult<String> {
    c.query_row("SELECT id FROM departments WHERE name=?1", [name], |r| r.get(0))
        .optional()?
        .ok_or_else(|| ApiError::BadRequest(format!("no department named {name:?}")))
}

/// The department this agent leads; the inbox tools are for leads only.
fn led_department(c: &Connection, agent: &str) -> ApiResult<String> {
    c.query_row("SELECT id FROM departments WHERE lead_agent_id=?1", [agent], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or(ApiError::Forbidden)
}

/// Managers propose plans instead of creating sub-tasks where the project wants plan approval.
async fn plan_required(st: &WorkerState, caller: &RunCaller) -> ApiResult<bool> {
    let caller = caller.clone();
    db(st, move |c| {
        let agent = store::get_agent(c, &caller.agent_id)?;
        let project = task_or_404(c, &caller.task_id)?.project_id;
        Ok(agent.and_then(|a| a.role).as_deref() == Some("manager")
            && domain::is_on(c, "plan_approval", project.as_deref())?)
    })
    .await
}

const MAX_PLAN_STEPS: usize = 30;

/// Spec §4: the plan goes to a person, the task waits blocked, and this run ends.
async fn propose_plan(st: &WorkerState, caller: &RunCaller, args: Value) -> ApiResult<Value> {
    if caller.mentioned {
        return Err(ApiError::Forbidden);
    }
    let summary = required(&args, "summary")?;
    let raw = args.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
    if raw.is_empty() || raw.len() > MAX_PLAN_STEPS {
        return Err(ApiError::BadRequest(format!("a plan has 1 to {MAX_PLAN_STEPS} steps")));
    }
    let c2 = caller.clone();
    db(st, move |c| {
        let project = api::task_or_404(c, &c2.task_id)?.project_id;
        // A second proposal would block the task and lose the wake when the sub-tasks finish.
        // shortcut: plans do not record the tasks they created, so any open sub-task counts.
        let under_way: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM plans WHERE task_id=?1 AND status='approved')
                AND EXISTS(SELECT 1 FROM tasks WHERE parent_task_id=?1 AND status NOT IN ('done', 'cancelled'))",
            [&c2.task_id],
            |r| r.get(0),
        )?;
        if under_way {
            return Err(ApiError::BadRequest(
                "This task's approved plan is under way: its sub-tasks exist (get_task lists them). \
                 Do not propose it again; end this run, you are woken when they are all done."
                    .into(),
            ));
        }
        let mut steps = Vec::new();
        for (i, step) in raw.iter().enumerate() {
            let title = arg_str(step, "title").ok_or_else(|| ApiError::BadRequest(format!("step {i} needs a title")))?;
            let agent = match arg_str(step, "assignee") {
                Some(n) => Some(
                    c.query_row("SELECT id FROM agents WHERE name=?1", [&n], |r| r.get::<_, String>(0))
                        .optional()?
                        .ok_or_else(|| ApiError::BadRequest(format!("step {i}: no agent named {n:?}")))?,
                ),
                None => None,
            };
            if let Some(a) = &agent {
                api::may_use_agent(c, &c2.actor(), a)
                    .map_err(|_| ApiError::BadRequest(format!("step {i}: that agent is someone's personal agent")))?;
            }
            let person = match arg_str(step, "person") {
                Some(n) => Some(
                    c.query_row("SELECT user_id FROM members WHERE name=?1 OR user_id=?1", [&n], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?
                    .ok_or_else(|| ApiError::BadRequest(format!("step {i}: no member named {n:?}")))?,
                ),
                None => None,
            };
            if agent.is_some() && person.is_some() {
                return Err(ApiError::BadRequest(format!("step {i}: an agent or a person, not both")));
            }
            if let Some(p) = &person
                && !api::may_take_tasks(c, p, project.as_deref())?
            {
                return Err(ApiError::BadRequest(format!("step {i}: that person may not work on tasks in this project")));
            }
            let after: Vec<usize> = step
                .get("after")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_u64).map(|n| n as usize).collect())
                .unwrap_or_default();
            if after.iter().any(|&a| a >= i) {
                return Err(ApiError::BadRequest(format!("step {i} may only wait for earlier steps")));
            }
            let department = arg_str(step, "department")
                .map(|n| department_named(c, &n))
                .transpose()
                .map_err(|_| ApiError::BadRequest(format!("step {i}: no such department")))?;
            steps.push(json!({"title": title, "description": arg_str(step, "description").unwrap_or_default(),
                              "assignee_agent_id": agent, "assignee_user_id": person, "department_id": department, "after": after}));
        }
        let tx = c.transaction()?;
        let id = crate::db::new_id();
        tx.execute(
            "INSERT INTO plans(id, task_id, agent_id, run_id, summary, steps, created_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, c2.task_id, c2.agent_id, c2.run_id, summary, Value::Array(steps.clone()).to_string(), crate::db::now_ms()],
        )?;
        let list: Vec<String> = steps
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}", i + 1, s["title"].as_str().unwrap_or_default()))
            .collect();
        store::insert_comment(
            &tx,
            &c2.task_id,
            "agent",
            Some(&c2.agent_id),
            &format!("Plan for approval: {summary}\n\n{}", list.join("\n")),
        )?;
        store::set_task_status(&tx, c2.actor().who(), &c2.task_id, "blocked")?;
        store::upsert_inbox_ref(
            &tx,
            "plan",
            Some(&c2.task_id),
            Some(&c2.run_id),
            Some(&id),
            &format!("{} proposes a plan of {} steps: {summary}", c2.agent_name, steps.len()),
        )?;
        audit::record(&tx, c2.actor().who(), "plan.propose", &id, &json!({"task": c2.task_id, "steps": steps.len()}))?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    st.sched.stop_run_soon(caller.run_id.clone(), StopReason::WaitingHuman);
    Ok(json!(
        "Your plan is with a person. Stop working now: this run ends, and you will be woken with the decision."
    ))
}

/// Spec §7: the request goes to the gate, the task waits blocked, and this run ends.
async fn request_approval(st: &WorkerState, caller: &RunCaller, args: Value) -> ApiResult<Value> {
    if caller.mentioned {
        return Err(ApiError::Forbidden);
    }
    let action = required(&args, "action")?;
    let detail = arg_str(&args, "detail").unwrap_or_default();
    let wanted = arg_str(&args, "gate");
    let (c2, vault) = (caller.clone(), st.sched.vault().cloned());
    let (a2, d2) = (action.clone(), detail.clone());
    let (gate, token, id, title) = db(st, move |c| {
        // HyperGate is reached only through the `server_*` tools, which check `servers`.
        let gates: Vec<_> = super::gates::list(c)?
            .into_iter()
            .filter(|g| g.name != super::hypergate::GATE)
            .collect();
        let gate = match wanted {
            Some(n) => gates.into_iter().find(|g| g.name == n),
            None if gates.len() == 1 => gates.into_iter().next(),
            None => None,
        }
        .ok_or_else(|| ApiError::BadRequest("no such approval gate (name it if the company has several)".into()))?;
        let token =
            super::gates::token(c, vault.as_deref(), &gate).map_err(|e| ApiError::BadRequest(format!("{e:#}")))?;
        let title = task_or_404(c, &c2.task_id)?.title;
        let id = super::gates::insert(c, &gate.name, &c2.task_id, &c2.agent_id, &a2, &d2)
            .map_err(|e| ApiError::BadRequest(format!("{e:#}")))?;
        Ok((gate, token, id, title))
    })
    .await?;
    let sub = super::gates::Submission {
        request_id: &id,
        company: &st.company,
        agent: &caller.agent_name,
        task_id: &caller.task_id,
        task_title: &title,
        action: &action,
        detail: &detail,
    };
    let submitted = super::gates::submit(&gate, &token, &sub)
        .await
        .map_err(|e| format!("{e:#}"));
    let (c2, id2, result) = (caller.clone(), id.clone(), submitted.clone());
    db(st, move |c| {
        let tx = c.transaction()?;
        match &result {
            Ok(gate_id) => {
                tx.execute("UPDATE gate_requests SET gate_id=?2 WHERE id=?1", params![id2, gate_id])?;
                store::insert_comment(
                    &tx,
                    &c2.task_id,
                    "agent",
                    Some(&c2.agent_id),
                    &format!("Asked gate {} for: {action}", gate.name),
                )?;
                store::set_task_status(&tx, c2.actor().who(), &c2.task_id, "blocked")?;
                // Whether HyperHQ may decide it is known only once the gate answers: the
                // buttons are offered anyway, and a press then says it is decided at the gate.
                store::upsert_inbox_ref(
                    &tx,
                    "gate",
                    Some(&c2.task_id),
                    Some(&c2.run_id),
                    Some(&id2),
                    &format!("{} asks gate {} for: {action}", c2.agent_name, gate.name),
                )?;
                audit::record(
                    &tx,
                    c2.actor().who(),
                    "gate.request",
                    &id2,
                    &json!({"gate": gate.name, "action": action}),
                )?;
            }
            Err(_) => {
                tx.execute("DELETE FROM gate_requests WHERE id=?1", [&id2])?;
            }
        }
        tx.commit()?;
        Ok(())
    })
    .await?;
    if let Err(e) = submitted {
        return Err(ApiError::BadRequest(format!("the gate did not take the request: {e}")));
    }
    st.sched.stop_run_soon(caller.run_id.clone(), StopReason::WaitingHuman);
    Ok(
        json!({"request_id": id, "message": "The gate has your request. Stop working now: this run ends, and you are woken with the decision."}),
    )
}

/// The agent's `ask_human` setting: block (wait for the answer) or assume (record and go on).
async fn asks_block(st: &WorkerState, caller: &RunCaller) -> ApiResult<bool> {
    let agent = caller.agent_id.clone();
    let a = db(st, move |c| Ok(store::get_agent(c, &agent)?)).await?;
    Ok(a.is_none_or(|a| a.config.ask_human == store::AskHuman::Block))
}

const MAX_LABEL: usize = 40;
const MAX_CONSEQUENCE: usize = 200;

/// The `options` and `recommended` of `ask_human`; none when the question is open-ended.
fn choices_arg(args: &Value) -> Result<Option<Choices>, String> {
    let Some(options) = args.get("options").filter(|o| !o.is_null()) else {
        return Ok(None);
    };
    let options: Vec<Choice> = serde_json::from_value(options.clone()).map_err(|e| {
        format!("`options` must be a list of objects with a `label` and an optional `consequence`: {e}")
    })?;
    let recommended = args.get("recommended").and_then(Value::as_u64);
    let recommended = recommended.ok_or("`recommended` (an index from 0) is required with `options`")?;
    checked_choices(options, recommended as usize).map(Some)
}

/// Options as they are stored: each text on one line. A label becomes a comment by the person who
/// picks it, so it must not be able to wake other agents.
fn checked_choices(mut options: Vec<Choice>, recommended: usize) -> Result<Choices, String> {
    if !(2..=4).contains(&options.len()) {
        return Err("give 2 to 4 `options`, or none".into());
    }
    if recommended >= options.len() {
        return Err("`recommended` must be the index (from 0) of one of the `options`".into());
    }
    let one_line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut seen = std::collections::HashSet::new();
    for o in &mut options {
        o.label = one_line(&o.label);
        o.consequence = o.consequence.as_deref().map(one_line).filter(|c| !c.is_empty());
        if o.label.is_empty() || o.label.chars().count() > MAX_LABEL {
            return Err(format!("each option needs a `label` of 1 to {MAX_LABEL} characters"));
        }
        if o.label.contains('@') {
            return Err("an option's `label` must not contain @".into());
        }
        if o.consequence
            .as_ref()
            .is_some_and(|c| c.chars().count() > MAX_CONSEQUENCE)
        {
            return Err(format!("a `consequence` has at most {MAX_CONSEQUENCE} characters"));
        }
        if !seen.insert(o.label.to_lowercase()) {
            return Err(format!("the label {:?} is there twice", o.label));
        }
    }
    Ok(Choices { recommended, options })
}

/// The options of the CLI's own question tool. None (the question is then asked without them) if
/// there are several questions, one click can't answer it, or they don't fit `checked_choices`.
pub(super) fn cli_choices(questions: &[Value]) -> Option<Choices> {
    const MARK: &str = "(Recommended)";
    let [q] = questions else { return None };
    if q["multiSelect"] == true {
        return None;
    }
    let raw = q["options"].as_array()?;
    let label = |o: &Value| o["label"].as_str().unwrap_or_default().trim().to_owned();
    let recommended = raw.iter().position(|o| label(o).ends_with(MARK)).unwrap_or(0);
    let options = raw
        .iter()
        .map(|o| Choice {
            label: label(o).trim_end_matches(MARK).to_owned(),
            consequence: o["description"].as_str().map(|d| {
                let short: String = d.chars().take(MAX_CONSEQUENCE - 1).collect();
                if short.len() < d.len() { short + "…" } else { short }
            }),
        })
        .collect();
    checked_choices(options, recommended).ok()
}

/// The question with its options as a numbered list.
fn with_choices(question: &str, choices: Option<&Choices>) -> String {
    let Some(c) = choices else { return question.to_owned() };
    let mut text = format!("{question}\n");
    for (i, o) in c.options.iter().enumerate() {
        text.push_str(&format!("\n{}. {}", i + 1, o.label));
        if i == c.recommended {
            text.push_str(" (recommended)");
        }
        if let Some(why) = &o.consequence {
            text.push_str(&format!(": {why}"));
        }
    }
    text
}

/// Spec §6.9: waiting for a person never holds a run slot. The question goes to the thread and the
/// inbox, the task is blocked, and this run ends; the answer wakes a fresh run.
pub(super) async fn ask_human(
    st: &WorkerState,
    caller: &RunCaller,
    question: String,
    choices: Option<Choices>,
) -> ApiResult<Value> {
    let full = with_choices(&question, choices.as_ref());
    if caller.mentioned {
        // Not this agent's task to block: the question goes to the thread for the people in it.
        api::comment_as(st, caller.actor(), caller.task_id.clone(), format!("Question: {full}")).await?;
        return Ok(json!(
            "Posted your question in the thread. You were only mentioned here, so finish without waiting for it."
        ));
    }
    if !asks_block(st, caller).await? {
        let pick = choices.as_ref().map(|c| &c.options[c.recommended].label);
        let body = match pick {
            Some(label) => format!("Question (no answer needed): {full}\n\nAssumption: {label}"),
            None => format!("Assumption (no answer needed): {question}"),
        };
        api::comment_as(st, caller.actor(), caller.task_id.clone(), body).await?;
        if let Some(label) = pick {
            return Ok(json!(format!(
                "Recorded as an assumption. Continue with the recommended option: {label}"
            )));
        }
        return Ok(json!("Recorded as an assumption. Continue on that basis."));
    }
    let c2 = caller.clone();
    db(st, move |c| {
        let tx = c.transaction()?;
        store::insert_comment(
            &tx,
            &c2.task_id,
            "agent",
            Some(&c2.agent_id),
            &format!("Question: {full}"),
        )?;
        store::set_task_status(&tx, c2.actor().who(), &c2.task_id, "blocked")?;
        store::upsert_question(
            &tx,
            &c2.task_id,
            &c2.run_id,
            &format!("{} asks: {question}", c2.agent_name),
            &format!("{} asks: {full}", c2.agent_name),
            choices.as_ref(),
        )?;
        tx.commit()?;
        Ok(())
    })
    .await?;
    st.sched.stop_run_soon(caller.run_id.clone(), StopReason::WaitingHuman);
    Ok(json!(
        "Your question is with a person. Stop working now: this run ends, and you will be woken with the answer."
    ))
}

/// Spec §5/§7: agents may edit agents only with `may_edit_agents`, only themselves or their direct
/// reports, and never widen their own permissions; everything else becomes a proposal.
async fn propose_agent_change(st: &WorkerState, caller: &RunCaller, args: Value) -> ApiResult<Value> {
    let name = required(&args, "agent")?;
    let body = required(&args, "agent_md")?;
    let reason = required(&args, "reason")?;
    let doc = agents::parse(&body).map_err(ApiError::BadRequest)?;
    let c2 = caller.clone();
    db(st, move |c| {
        let target: Option<(String, Option<String>)> = c
            .query_row("SELECT id, reports_to FROM agents WHERE name=?1", [&name], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let me = agents::doc_of(c, &c2.agent_id)?
            .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("caller agent missing")))?;
        let Some((target_id, reports_to)) = target else {
            return propose_new_agent(c, &c2, &me.front, &name, &doc, &body, &reason);
        };
        let may_edit = me.front.permissions.get("may_edit_agents").copied().unwrap_or(false);
        let is_self = target_id == c2.agent_id;
        // A personal agent leads nobody: it could otherwise take over a reporting line whose
        // manager was renamed or removed, just by its name.
        let personal: bool = c.query_row(
            "SELECT owner_user_id IS NOT NULL FROM agents WHERE id=?1",
            [&c2.agent_id],
            |r| r.get(0),
        )?;
        let is_report = !personal && reports_to.as_deref() == Some(c2.agent_name.as_str());
        let current = agents::doc_of(c, &target_id)?;
        let widens = agents::grants_beyond(&me.front, current.as_ref().map(|d| &d.front), &doc.front);
        // Telegram shows only the reason, so its buttons may apply only a change that gives the
        // agent nothing it lacks now (no new right, secret, host, connector, budget or limit). Nor
        // may they rewrite an agent that runs in a looser mode than its proposer.
        let harmless = current.as_ref().is_some_and(|d| {
            d.front.permission_mode <= me.front.permission_mode
                && !agents::grants_beyond(&d.front, Some(&d.front), &doc.front)
        });
        let tx = c.transaction()?;
        if may_edit && (is_self || is_report) && !widens && !c2.mentioned {
            agents::save(&tx, Some(&target_id), &doc, c2.actor().who()).map_err(|e| match e {
                agents::SaveError::Invalid(m) => ApiError::BadRequest(m),
                agents::SaveError::Db(e) => ApiError::Internal(e),
            })?;
            tx.commit()?;
            return Ok(json!(format!("Applied: {name} now has a new revision.")));
        }
        let id = crate::db::new_id();
        tx.execute(
            "INSERT INTO proposals(id, agent_id, target_agent_id, body, reason, task_id, status, created_ms, base_rev)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8)",
            params![
                id,
                c2.agent_id,
                target_id,
                body,
                reason,
                c2.task_id,
                crate::db::now_ms(),
                agents::latest_rev(&tx, &target_id)?
            ],
        )?;
        store::upsert_inbox_ref(
            &tx,
            "agent_change",
            Some(&c2.task_id),
            Some(&c2.run_id),
            harmless.then_some(id.as_str()),
            &format!("{} proposes a change to {name}: {reason}", c2.agent_name),
        )?;
        tx.commit()?;
        Ok(json!("Proposed. A person decides; you do not need to wait for it."))
    })
    .await
}

/// A new agent is always a person's decision; it may not get rights its proposer lacks.
fn propose_new_agent(
    c: &mut Connection,
    caller: &RunCaller,
    me: &agents::Front,
    name: &str,
    doc: &agents::AgentDoc,
    body: &str,
    reason: &str,
) -> ApiResult<Value> {
    if doc.front.name != name {
        return Err(ApiError::BadRequest(format!(
            "no agent named {name:?}; for a new agent, use the same name in agent and in the AGENT.md"
        )));
    }
    let personal: bool = c.query_row(
        "SELECT owner_user_id IS NOT NULL FROM agents WHERE id=?1",
        [&caller.agent_id],
        |r| r.get(0),
    )?;
    if personal {
        return Err(ApiError::BadRequest(
            "a personal agent cannot propose new agents".into(),
        ));
    }
    if agents::grants_beyond(me, None, &doc.front) {
        return Err(ApiError::BadRequest(
            "the new agent would get a permission, secret, connector or limit you lack; leave it out, a person can add it later. Its `permission_mode` (auto when left out) may not be looser than yours either: if you are `manual`, write `permission_mode: manual`".into(),
        ));
    }
    let tx = c.transaction()?;
    tx.execute(
        "INSERT INTO proposals(id, agent_id, target_agent_id, body, reason, task_id, status, created_ms)
         VALUES(?1, ?2, NULL, ?3, ?4, ?5, 'pending', ?6)",
        params![
            crate::db::new_id(),
            caller.agent_id,
            body,
            reason,
            caller.task_id,
            crate::db::now_ms()
        ],
    )?;
    store::upsert_inbox(
        &tx,
        "agent_change",
        Some(&caller.task_id),
        Some(&caller.run_id),
        &format!("{} proposes a new agent {name}: {reason}", caller.agent_name),
    )?;
    tx.commit()?;
    Ok(json!(
        "Proposed. A person decides whether to create the agent; you do not need to wait for it."
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::adapter::claude::ClaudeCli;
    use crate::config::Limits;
    use crate::db::{COMPANY_MIGRATIONS, Db, open_memory};
    use crate::worker::scheduler::{Scheduler, SchedulerConfig};
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use std::time::Duration;
    use tower::ServiceExt;

    pub(crate) struct Fx {
        pub app: Router,
        pub st: Arc<WorkerState>,
        pub token: String,
        pub task: String,
        pub run: String,
        other_task: String,
        _dir: tempfile::TempDir,
    }

    async fn fx() -> Fx {
        fx_with(Duration::from_secs(30)).await
    }

    /// `sudo_wait`: how long `request_sudo` waits.
    pub(crate) async fn fx_with(sudo_wait: Duration) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let cfg = SchedulerConfig {
            limits: Limits::default(),
            tasks_dir: dir.path().join("tasks"),
            env: vec![],
            minute: Duration::from_secs(60),
            sigint_grace: Duration::from_millis(100),
            sigterm_grace: Duration::from_millis(100),
            chat_idle: Duration::from_secs(600),
            mcp: None,
            sandbox: None,
            allow_unsandboxed_runners: true,
            secrets: Some(crate::worker::scheduler::SecretSetup {
                vault: Arc::new(crate::worker::secrets::Vault::open(&dir.path().join("secret.key")).unwrap()),
                root: dir.path().join("run-secrets"),
            }),
        };
        let sched = Scheduler::new(
            Db::new(open_memory(COMPANY_MIGRATIONS).unwrap()),
            cfg,
            Arc::new(ClaudeCli {
                bin: "/nonexistent".into(),
            }),
        );
        let mut st = WorkerState::new("lab", sched);
        st.sudo_wait = sudo_wait;
        let st = Arc::new(st);
        st.set_front_hash(Some(crate::auth::sha256_hex("front")));
        let (token, hash) = crate::auth::new_token();
        let (task, run, other_task) = st
            .sched
            .db()
            .call(move |c| {
                // Waits for answers: most question tests are about the blocking path; the
                // assume tests switch it.
                let waits = store::AgentConfig {
                    ask_human: store::AskHuman::Block,
                    ..Default::default()
                };
                let lead = store::insert_agent(c, "lead", "m", "medium", "p", &waits)?;
                store::insert_agent(c, "helper", "m", "medium", "p", &Default::default())?;
                let t = store::insert_simple_task(c, "main", "d", Some(&lead.id))?;
                let other = store::insert_simple_task(c, "other", "d", None)?;
                let run = store::enqueue_run(c, &lead.id, &t.id, "assignment", 1, 0)?.unwrap();
                store::mark_running(c, &run)?;
                c.execute("UPDATE runs SET token_hash=?2 WHERE id=?1", params![run, hash])?;
                Ok((t.id, run, other.id))
            })
            .await
            .unwrap();
        Fx {
            app: api::router(st.clone()).merge(api::mcp_router(st.clone())),
            st,
            token,
            task,
            run,
            other_task,
            _dir: dir,
        }
    }

    pub(crate) async fn call(fx: &Fx, token: &str, name: &str, arguments: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri("/mcp/call")
            .header("content-type", "application/json")
            .header("authorization", format!("Run {token}"))
            .body(Body::from(json!({"name": name, "arguments": arguments}).to_string()))
            .unwrap();
        let resp = fx.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub(crate) fn text(v: &Value) -> String {
        v["content"][0]["text"].as_str().unwrap_or("").to_owned()
    }

    #[tokio::test]
    async fn through_the_front_only_a_runner_runs_token_works() {
        let fx = fx().await;
        let via_front = |token: &str| {
            Request::builder()
                .method("GET")
                .uri("/mcp/tools")
                .header("authorization", format!("Run {token}"))
                .header("x-hyperhq-front", "front")
                .body(Body::empty())
                .unwrap()
        };
        let s = fx.app.clone().oneshot(via_front(&fx.token)).await.unwrap().status();
        assert_eq!(
            s,
            StatusCode::UNAUTHORIZED,
            "a run on the server is not reached from outside"
        );
        let run = fx.run.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE runs SET runner='mac' WHERE id=?1", [run])?))
            .await
            .unwrap();
        let s = fx.app.clone().oneshot(via_front(&fx.token)).await.unwrap().status();
        assert_eq!(s, StatusCode::OK, "a runner's run is");
        assert_eq!(
            call(&fx, &fx.token, "get_task", json!({})).await.0,
            StatusCode::OK,
            "the socket still works"
        );
    }

    #[tokio::test]
    async fn mcp_call_requires_live_run_token() {
        let fx = fx().await;
        assert_eq!(
            call(&fx, "wrong", "get_task", json!({})).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (s, v) = call(&fx, &fx.token, "get_task", json!({})).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["isError"], false);
        assert!(text(&v).contains("\"main\""));
        let run = fx.run.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE runs SET status='finished' WHERE id=?1", [run])?))
            .await
            .unwrap();
        assert_eq!(
            call(&fx, &fx.token, "get_task", json!({})).await.0,
            StatusCode::UNAUTHORIZED,
            "token dies with the run"
        );
    }

    #[tokio::test]
    async fn agent_writes_only_its_tasks() {
        let fx = fx().await;
        let (_, v) = call(&fx, &fx.token, "comment", json!({"body": "progress"})).await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "comment",
            json!({"body": "x", "task_id": fx.other_task}),
        )
        .await;
        assert_eq!(v["isError"], true);
        let (_, v) = call(&fx, &fx.token, "get_task", json!({"task_id": fx.other_task})).await;
        assert_eq!(v["isError"], false, "reading other tasks is fine");
        let (_, v) = call(&fx, &fx.token, "set_status", json!({"status": "cancelled"})).await;
        assert_eq!(v["isError"], true, "agents cannot cancel");
        let (_, v) = call(&fx, &fx.token, "nope", json!({})).await;
        assert!(text(&v).contains("unknown tool"));
    }

    #[tokio::test]
    async fn set_title_renames_the_run_task_only() {
        let fx = fx().await;
        let (_, v) = call(&fx, &fx.token, "set_title", json!({"title": "  Fix the login page  "})).await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(&fx, &fx.token, "get_task", json!({})).await;
        assert!(text(&v).contains("\"Fix the login page\""), "{v}");
        for bad in [
            json!({"title": "two\nlines"}),
            json!({"title": "x".repeat(121)}),
            json!({"title": " "}),
        ] {
            let (_, v) = call(&fx, &fx.token, "set_title", bad).await;
            assert_eq!(v["isError"], true, "{v}");
        }
        let (_, v) = call(
            &fx,
            &fx.token,
            "set_title",
            json!({"title": "x", "task_id": fx.other_task}),
        )
        .await;
        assert_eq!(v["isError"], true, "not its task");
    }

    #[tokio::test]
    async fn knowledge_is_read_and_written_without_lost_edits() {
        let fx = fx().await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "write_knowledge",
            json!({"title": "Runbook", "body": "restart nginx"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(&fx, &fx.token, "get_task", json!({})).await;
        assert!(text(&v).contains("Runbook"), "new pages are attached to the run's task");
        // Updating an existing page needs its revision, so nobody's edit is lost silently.
        let (_, v) = call(
            &fx,
            &fx.token,
            "write_knowledge",
            json!({"title": "Runbook", "body": "x"}),
        )
        .await;
        assert_eq!(v["isError"], true);
        assert!(text(&v).contains("base_revision"));
        let (_, v) = call(
            &fx,
            &fx.token,
            "write_knowledge",
            json!({"title": "Runbook", "body": "restart nginx, then php", "base_revision": 1}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "write_knowledge",
            json!({"title": "Runbook", "body": "stale", "base_revision": 1}),
        )
        .await;
        assert!(text(&v).contains("changed meanwhile"), "{v}");
        let (_, v) = call(&fx, &fx.token, "read_knowledge", json!({"title": "Runbook"})).await;
        let page: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(
            (page["revision"].as_i64(), page["body"].as_str()),
            (Some(2), Some("restart nginx, then php"))
        );
        let (_, v) = call(&fx, &fx.token, "read_knowledge", json!({"query": "php"})).await;
        assert!(text(&v).contains("Runbook"));
        // In a project task, the company page read by title is the one written back.
        let (_, ops) = human(&fx, "POST", "/projects", json!({"name": "ops"})).await;
        let ops = ops["id"].as_str().unwrap().to_owned();
        human(&fx, "PATCH", &format!("/tasks/{}", fx.task), json!({"project_id": ops})).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "write_knowledge",
            json!({"title": "Runbook", "body": "restart nginx, php, then redis", "base_revision": 2}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(&fx, &fx.token, "read_knowledge", json!({"title": "Runbook"})).await;
        let page: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(
            (page["revision"].as_i64(), page["project_id"].is_null()),
            (Some(3), true),
            "no shadow copy in the project"
        );
        let (_, v) = call(
            &fx,
            &fx.token,
            "write_knowledge",
            json!({"title": "Nowhere", "body": "x", "base_revision": 1}),
        )
        .await;
        assert_eq!(
            v["isError"], true,
            "an update of a page that does not exist is an error: {v}"
        );
        // A page of a project with documents switched off stays closed, even by id.
        let (_, p) = human(&fx, "POST", "/projects", json!({"name": "hr"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        let (_, d) = human(
            &fx,
            "POST",
            "/documents",
            json!({"title": "Salaries", "project_id": pid}),
        )
        .await;
        let did = d["id"].as_str().unwrap().to_owned();
        let (s, _) = human(
            &fx,
            "PUT",
            "/settings/documents",
            json!({"value": "off", "project_id": pid}),
        )
        .await;
        assert!(s.is_success());
        let (_, v) = call(&fx, &fx.token, "read_knowledge", json!({"id": did})).await;
        assert_eq!(v["isError"], true, "{v}");
        // Nor can an agent whose task is in that project write the company page by title.
        human(&fx, "PATCH", &format!("/tasks/{}", fx.task), json!({"project_id": pid})).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "write_knowledge",
            json!({"title": "Runbook", "body": "x", "base_revision": 3}),
        )
        .await;
        assert_eq!(v["isError"], true, "documents are off in the task's project: {v}");
    }

    #[tokio::test]
    async fn create_subtask_wakes_assignee_and_parent_later() {
        let fx = fx().await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "create_subtask",
            json!({"title": "check disks", "assignee": "helper"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let sub: Value = serde_json::from_str(&text(&v)).unwrap();
        let sub_id = sub["task_id"].as_str().unwrap().to_owned();
        let (sid, parent) = (sub_id.clone(), fx.task.clone());
        let (sub_task, queued) = fx
            .st
            .sched
            .db()
            .call(move |c| {
                let t = store::get_task(c, &sid)?.unwrap();
                let q = store::runs_for_task(c, &sid)?
                    .into_iter()
                    .filter(|r| r.status == "queued")
                    .count();
                Ok((t, q))
            })
            .await
            .unwrap();
        assert_eq!(sub_task.parent_task_id.as_deref(), Some(parent.as_str()));
        assert_eq!(queued, 1, "the helper is woken");
        // The lead may change its sub-task.
        let (_, v) = call(
            &fx,
            &fx.token,
            "set_status",
            json!({"status": "done", "task_id": sub_id}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        // get_task shows sub-tasks and dependencies with their state, not bare ids.
        let (_, v) = call(
            &fx,
            &fx.token,
            "create_subtask",
            json!({"title": "report", "depends_on": [sub_id]}),
        )
        .await;
        let next: Value = serde_json::from_str(&text(&v)).unwrap();
        let (_, v) = call(&fx, &fx.token, "get_task", json!({})).await;
        let view: Value = serde_json::from_str(&text(&v)).unwrap();
        let disks = json!({"id": sub_id, "title": "check disks", "status": "done", "assignee": "helper"});
        let children = view["children"].as_array().unwrap();
        assert!(children.contains(&disks), "{view}");
        assert!(
            children
                .iter()
                .any(|c| c["title"] == "report" && c["assignee"].is_null()),
            "{view}"
        );
        let (_, v) = call(&fx, &fx.token, "get_task", json!({"task_id": next["task_id"]})).await;
        let view: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(view["depends_on"], json!([disks]), "{view}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "create_subtask",
            json!({"title": "x", "assignee": "ghost"}),
        )
        .await;
        assert!(text(&v).contains("ghost"));
    }

    #[tokio::test]
    async fn report_and_comments_paging() {
        let fx = fx().await;
        for i in 0..5 {
            call(&fx, &fx.token, "comment", json!({"body": format!("c{i}")})).await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let (_, v) = call(&fx, &fx.token, "get_comments", json!({"limit": 2})).await;
        let page: Vec<Value> = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(
            page.iter().map(|c| c["body"].as_str().unwrap()).collect::<Vec<_>>(),
            ["c4", "c3"]
        );
        let before = page[1]["created_ms"].as_i64().unwrap();
        let (_, v) = call(&fx, &fx.token, "get_comments", json!({"limit": 2, "before_ms": before})).await;
        let page: Vec<Value> = serde_json::from_str(&text(&v)).unwrap();
        assert!(page.iter().all(|c| c["created_ms"].as_i64().unwrap() < before));
        // Comments in one millisecond: paging by id skips none of them.
        let t = fx.task.clone();
        let total: i64 = fx
            .st
            .sched
            .db()
            .call(move |c| {
                c.execute("UPDATE comments SET created_ms=1000 WHERE task_id=?1", [&t])?;
                Ok(c.query_row("SELECT COUNT(*) FROM comments WHERE task_id=?1", [&t], |r| r.get(0))?)
            })
            .await
            .unwrap();
        let mut seen = Vec::new();
        let mut cursor = json!({"limit": 2});
        loop {
            let (_, v) = call(&fx, &fx.token, "get_comments", cursor.clone()).await;
            let page: Vec<Value> = serde_json::from_str(&text(&v)).unwrap();
            let Some(last) = page.last() else { break };
            cursor = json!({"limit": 2, "before": last["id"]});
            seen.extend(page.iter().map(|c| c["id"].as_str().unwrap().to_owned()));
        }
        assert_eq!(seen.len() as i64, total, "{seen:?}");
        let (_, v) = call(&fx, &fx.token, "report", json!({"text": "All disks fine."})).await;
        assert_eq!(v["isError"], false);
        let run = fx.run.clone();
        let rep: Option<String> = fx
            .st
            .sched
            .db()
            .call(move |c| Ok(c.query_row("SELECT agent_report FROM runs WHERE id=?1", [run], |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(rep.as_deref(), Some("All disks fine."));
    }

    /// A request from a person (instance admin) through the front.
    pub(crate) async fn human(fx: &Fx, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("x-hyperhq-front", "front")
            .header("x-hyperhq-user-id", "boss")
            .header("x-hyperhq-user-name", "Boss")
            .header("x-hyperhq-instance-admin", "1")
            .body(if body.is_null() {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .unwrap();
        let resp = fx.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub(crate) async fn task_status(fx: &Fx) -> String {
        let t = fx.task.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(store::get_task(c, &t)?.unwrap().status))
            .await
            .unwrap()
    }

    pub(crate) async fn queued_triggers(fx: &Fx) -> Vec<String> {
        let t = fx.task.clone();
        fx.st
            .sched
            .db()
            .call(move |c| {
                Ok(store::runs_for_task(c, &t)?
                    .into_iter()
                    .filter(|r| r.status == "queued")
                    .map(|r| r.trigger)
                    .collect())
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn blocked_question_blocks_task_and_answer_wakes() {
        let fx = fx().await;
        let (_, v) = call(&fx, &fx.token, "ask_human", json!({"question": "Which disk?"})).await;
        assert!(text(&v).contains("this run ends"), "{v}");
        assert_eq!(task_status(&fx).await, "blocked");
        let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
        assert_eq!(inbox[0]["kind"], "question");
        // Mark the asking run finished, as the scheduler would after the stop.
        let run = fx.run.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE runs SET status='finished' WHERE id=?1", [run])?))
            .await
            .unwrap();
        let (s, _) = human(
            &fx,
            "POST",
            &format!("/tasks/{}/comments", fx.task),
            json!({"body": "sdb"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(queued_triggers(&fx).await, ["comment"]);
        let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
        assert_eq!(inbox, json!([]), "the answer resolves the question");
    }

    #[tokio::test]
    async fn assume_records_assumption() {
        let fx = fx().await;
        fx.st
            .sched
            .db()
            .call(|c| {
                Ok(c.execute(
                    "UPDATE agents SET config=json_set(config, '$.ask_human', 'assume') WHERE name='lead'",
                    [],
                )?)
            })
            .await
            .unwrap();
        let (_, v) = call(&fx, &fx.token, "ask_human", json!({"question": "Use sdb?"})).await;
        assert!(text(&v).contains("assumption"));
        assert_ne!(task_status(&fx).await, "blocked");
    }

    fn disks() -> Value {
        json!([{"label": "sdb", "consequence": "Wipes the old backups."}, {"label": "sdc"}])
    }

    async fn bodies(fx: &Fx) -> Vec<String> {
        let (_, t) = human(fx, "GET", &format!("/tasks/{}", fx.task), Value::Null).await;
        let list = t["comments"].as_array().unwrap();
        list.iter().map(|c| c["body"].as_str().unwrap().to_owned()).collect()
    }

    #[tokio::test]
    async fn a_question_with_options_becomes_a_decision_card() {
        let fx = fx().await;
        add_admin(&fx).await;
        let ask = json!({"question": "Which disk?", "options": disks(), "recommended": 1});
        let (_, v) = call(&fx, &fx.token, "ask_human", ask).await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(task_status(&fx).await, "blocked");
        let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
        assert_eq!(
            inbox[0]["choices"],
            json!({"recommended": 1, "options": [
                {"label": "sdb", "consequence": "Wipes the old backups."}, {"label": "sdc", "consequence": null}]})
        );
        assert_eq!(inbox[0]["message"], "lead asks: Which disk?");
        let list = "Which disk?\n\n1. sdb: Wipes the old backups.\n2. sdc (recommended)";
        assert!(bodies(&fx).await.contains(&format!("Question: {list}")));
        // The notification names this wording of the question and carries its options.
        let sent = fx
            .st
            .sched
            .db()
            .call(|c| crate::worker::notify::pending(c, crate::db::now_ms()))
            .await
            .unwrap();
        let o = sent.iter().find(|o| o.kind == "question").unwrap();
        let token = format!("{}:{}", inbox[0]["id"].as_str().unwrap(), inbox[0]["updated_ms"]);
        assert_eq!(o.ref_id.as_deref(), Some(token.as_str()));
        assert_eq!(o.choices.as_ref().unwrap().options[1].label, "sdc");
        assert_eq!(o.message, format!("lead asks: {list}"));

        // Asked again without options: the old ones are gone, also from the unsent notification.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        call(&fx, &fx.token, "ask_human", json!({"question": "How big?"})).await;
        let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
        assert_eq!(
            (inbox.as_array().unwrap().len(), &inbox[0]["choices"]),
            (1, &Value::Null)
        );
        let sent = fx
            .st
            .sched
            .db()
            .call(|c| crate::worker::notify::pending(c, crate::db::now_ms()))
            .await
            .unwrap();
        assert!(sent.iter().all(|o| o.choices.is_none()));
    }

    #[tokio::test]
    async fn bad_options_are_refused_with_the_reason() {
        let fx = fx().await;
        let long = "x".repeat(41);
        for (options, recommended, why) in [
            (json!([{"label": "a"}]), json!(0), "2 to 4"),
            (
                json!([{"label": "a"}, {"label": "b"}, {"label": "c"}, {"label": "d"}, {"label": "e"}]),
                json!(0),
                "2 to 4",
            ),
            (disks(), Value::Null, "recommended"),
            (disks(), json!(2), "recommended"),
            (disks(), json!(-1), "recommended"),
            (json!(["sdb", "sdc"]), json!(0), "label"),
            (json!([{"label": "a"}, {"label": " "}]), json!(0), "label"),
            (json!([{"label": "a"}, {"label": long}]), json!(0), "40"),
            (json!([{"label": "a"}, {"label": "A "}]), json!(0), "twice"),
            // The answer is posted as the person: it must not wake other agents.
            (json!([{"label": "a"}, {"label": "ask @helper"}]), json!(0), "@"),
        ] {
            let ask = json!({"question": "Which?", "options": options, "recommended": recommended});
            let (_, v) = call(&fx, &fx.token, "ask_human", ask.clone()).await;
            assert!(v["isError"] == true && text(&v).contains(why), "{ask}: {v}");
        }
        assert_ne!(task_status(&fx).await, "blocked");
        let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
        assert_eq!(inbox, json!([]));
        // 40 characters, not bytes; a label is one line.
        let options = json!([{"label": "ä".repeat(40)}, {"label": "two\nlines"}]);
        let (_, v) = call(
            &fx,
            &fx.token,
            "ask_human",
            json!({"question": "Which?", "options": options, "recommended": 0}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
        assert_eq!(inbox[0]["choices"]["options"][1]["label"], "two lines");
    }

    #[tokio::test]
    async fn assume_goes_on_with_the_recommended_option() {
        let fx = fx().await;
        fx.st
            .sched
            .db()
            .call(|c| {
                Ok(c.execute(
                    "UPDATE agents SET config=json_set(config, '$.ask_human', 'assume') WHERE name='lead'",
                    [],
                )?)
            })
            .await
            .unwrap();
        let ask = json!({"question": "Which disk?", "options": disks(), "recommended": 1});
        let (_, v) = call(&fx, &fx.token, "ask_human", ask).await;
        assert!(text(&v).contains("recommended option: sdc"), "{v}");
        assert_ne!(task_status(&fx).await, "blocked");
        let posted = bodies(&fx).await;
        assert!(
            posted
                .iter()
                .any(|b| b.contains("1. sdb") && b.ends_with("Assumption: sdc")),
            "{posted:?}"
        );
    }

    #[tokio::test]
    async fn a_request_cut_short_in_its_message_gets_no_buttons() {
        let fx = fx().await;
        fx.st
            .sched
            .db()
            .call(|c| {
                Ok(c.execute(
                    "INSERT OR IGNORE INTO members(user_id, name, role, created_ms) VALUES('adm', 'Adm', 'admin', 0)",
                    [],
                )?)
            })
            .await
            .unwrap();
        let long = format!("echo ok; {}", "x".repeat(400));
        call(
            &fx,
            &fx.token,
            "approve",
            json!({"tool_name": "Bash", "input": {"command": long}}),
        )
        .await;
        let refs: Vec<Option<String>> = fx
            .st
            .sched
            .db()
            .call(|c| {
                let mut q = c.prepare("SELECT ref_id FROM notifications WHERE kind='approval'")?;
                Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(refs, [None], "Allow must not cover a part nobody saw");
    }

    #[tokio::test]
    async fn approval_flow_is_idempotent() {
        let fx = fx().await;
        // Someone to notify.
        fx.st
            .sched
            .db()
            .call(|c| {
                Ok(c.execute(
                    "INSERT OR IGNORE INTO members(user_id, name, role, created_ms) VALUES('adm', 'Adm', 'admin', 0)",
                    [],
                )?)
            })
            .await
            .unwrap();
        let req = json!({"tool_name": "Bash", "input": {"command": "systemctl restart jellyfin"}});
        let (_, v) = call(&fx, &fx.token, "approve", req.clone()).await;
        let answer: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(answer["behavior"], "deny");
        assert_eq!(task_status(&fx).await, "blocked");
        call(&fx, &fx.token, "approve", req.clone()).await;
        let (_, list) = human(&fx, "GET", "/approvals", Value::Null).await;
        assert_eq!(list.as_array().unwrap().len(), 1, "the same request is filed once");
        let id = list[0]["id"].as_str().unwrap().to_owned();
        // The notification names the approval, so Telegram can offer buttons for it.
        let refs: Vec<Option<String>> = fx
            .st
            .sched
            .db()
            .call(|c| {
                let mut q = c.prepare("SELECT ref_id FROM notifications WHERE kind='approval'")?;
                Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert!(
            !refs.is_empty() && refs.iter().all(|r| r.as_deref() == Some(id.as_str())),
            "{refs:?}"
        );
        let run = fx.run.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE runs SET status='finished' WHERE id=?1", [run])?))
            .await
            .unwrap();
        let (s, _) = human(&fx, "POST", &format!("/approvals/{id}/decide"), json!({"allow": true})).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert_eq!(queued_triggers(&fx).await, ["approval"]);
        // The next run of the same agent on the same task gets the same call allowed.
        let (token, hash) = crate::auth::new_token();
        let (a, t) = (fx.task.clone(), fx.task.clone());
        fx.st
            .sched
            .db()
            .call(move |c| {
                let run: String =
                    c.query_row("SELECT id FROM runs WHERE task_id=?1 AND status='queued'", [a], |r| {
                        r.get(0)
                    })?;
                store::mark_running(c, &run)?;
                c.execute("UPDATE runs SET token_hash=?2 WHERE id=?1", params![run, hash])?;
                let _ = t;
                Ok(())
            })
            .await
            .unwrap();
        let (_, v) = call(&fx, &token, "approve", req).await;
        let answer: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(answer["behavior"], "allow");
        assert_eq!(answer["updatedInput"]["command"], "systemctl restart jellyfin");
        let (s, _) = human(&fx, "POST", &format!("/approvals/{id}/decide"), json!({"allow": false})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "decided once");
    }

    #[tokio::test]
    async fn ask_user_question_becomes_human_question() {
        let fx = fx().await;
        let req = json!({"tool_name": "AskUserQuestion", "input": {"questions": [{"question": "Which disk should I wipe?", "options": []}]}});
        let (_, v) = call(&fx, &fx.token, "approve", req).await;
        let answer: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(answer["behavior"], "deny");
        let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
        assert_eq!(inbox[0]["kind"], "question");
        assert!(
            inbox[0]["message"]
                .as_str()
                .unwrap()
                .contains("Which disk should I wipe?")
        );
    }

    #[tokio::test]
    async fn one_cli_question_keeps_its_options() {
        let q = |label: &str, multi: bool| {
            json!({"question": "Which disk?", "multiSelect": multi, "options": [
                {"label": "sdb", "description": "Wipes\nit. ".to_owned() + &"x".repeat(400)},
                {"label": label, "description": "Keeps it."}]})
        };
        let (marked, plain) = (q("sdc (Recommended)", false), q("sdc", false));
        let (long, multi) = (q(&"x".repeat(41), false), q("sdc", true));
        // (questions, the recommended option and its label; none: the text alone, as without options)
        for (questions, want) in [
            (json!([marked]), Some((1, "sdc"))),
            (json!([plain]), Some((0, "sdb"))),
            (json!([plain, marked]), None),
            (json!([long]), None),
            (json!([multi]), None),
        ] {
            let fx = fx().await;
            let req = json!({"tool_name": "AskUserQuestion", "input": {"questions": questions}});
            let (_, v) = call(&fx, &fx.token, "approve", req).await;
            let answer: Value = serde_json::from_str(&text(&v)).unwrap();
            assert_eq!(answer["behavior"], "deny");
            let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
            assert!(inbox[0]["message"].as_str().unwrap().contains("Which disk?"), "{inbox}");
            let choices = &inbox[0]["choices"];
            let Some((i, label)) = want else {
                assert_eq!(choices, &Value::Null);
                continue;
            };
            assert_eq!(choices["recommended"], i);
            assert_eq!(choices["options"][i]["label"], label);
            assert_eq!(choices["options"][1]["consequence"], "Keeps it.");
            let cut = choices["options"][0]["consequence"].as_str().unwrap();
            assert!(cut.starts_with("Wipes it. x") && cut.ends_with('…'), "{cut}");
        }
    }

    /// An admin to notify, so shared items queue notifications.
    pub(crate) async fn add_admin(fx: &Fx) {
        fx.st
            .sched
            .db()
            .call(|c| {
                Ok(c.execute(
                    "INSERT OR IGNORE INTO members(user_id, name, role, created_ms) VALUES('adm', 'Adm', 'admin', 0)",
                    [],
                )?)
            })
            .await
            .unwrap();
    }

    /// What the notifications of `kind` name (Telegram's buttons decide that item), sorted.
    pub(crate) async fn notified_refs(fx: &Fx, kind: &'static str) -> Vec<Option<String>> {
        fx.st
            .sched
            .db()
            .call(move |c| {
                let mut q = c.prepare("SELECT DISTINCT ref_id FROM notifications WHERE kind=?1 ORDER BY ref_id")?;
                Ok(q.query_map([kind], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn agent_changes_need_the_right_and_never_widen_self() {
        let fx = fx().await;
        add_admin(&fx).await;
        let helper_md = "---\nname: helper\nmodel: m\nreports_to: lead\n---\nNew job";
        // An AGENT.md to compare with: without one, no change counts as harmless.
        let helper_id = fx
            .st
            .sched
            .db()
            .call(|c| {
                Ok(c.query_row("SELECT id FROM agents WHERE name='helper'", [], |r| {
                    r.get::<_, String>(0)
                })?)
            })
            .await
            .unwrap();
        let (s, _) = human(
            &fx,
            "PUT",
            &format!("/agents/{helper_id}/agent.md"),
            json!({"agent_md": "---\nname: helper\nmodel: m\nreports_to: lead\n---\nold"}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        // Without may_edit_agents: a proposal.
        let (_, v) = call(
            &fx,
            &fx.token,
            "propose_agent_change",
            json!({"agent": "helper", "agent_md": helper_md, "reason": "focus"}),
        )
        .await;
        assert!(text(&v).contains("Proposed"), "{v}");
        // Give the lead the right; make helper report to lead.
        let lead_md = "---\nname: lead\nmodel: m\npermissions:\n  may_edit_agents: true\n---\np";
        let (s, _) = human(
            &fx,
            "POST",
            "/agents/import",
            json!({"agent_md": "---\nname: tmp\nmodel: m\n---\nx"}),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let lead_id = fx
            .st
            .sched
            .db()
            .call(|c| Ok(c.query_row("SELECT id FROM agents WHERE name='lead'", [], |r| r.get::<_, String>(0))?))
            .await
            .unwrap();
        let (s, _) = human(
            &fx,
            "PUT",
            &format!("/agents/{lead_id}/agent.md"),
            json!({"agent_md": lead_md}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = human(
            &fx,
            "PUT",
            &format!("/agents/{helper_id}/agent.md"),
            json!({"agent_md": "---\nname: helper\nmodel: m\nreports_to: lead\n---\nold"}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (_, v) = call(
            &fx,
            &fx.token,
            "propose_agent_change",
            json!({"agent": "helper", "agent_md": helper_md, "reason": "focus"}),
        )
        .await;
        assert!(text(&v).contains("Applied"), "{v}");
        // Widening its own permissions is never applied directly.
        let widened = "---\nname: lead\nmodel: m\npermissions:\n  may_edit_agents: true\n  may_merge: true\n---\np";
        let (_, v) = call(
            &fx,
            &fx.token,
            "propose_agent_change",
            json!({"agent": "lead", "agent_md": widened, "reason": "need it"}),
        )
        .await;
        assert!(text(&v).contains("Proposed"), "{v}");
        let (_, props) = human(&fx, "GET", "/proposals", Value::Null).await;
        let pending: Vec<&Value> = props
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["status"] == "pending")
            .collect();
        assert_eq!(pending.len(), 2);
        let id = pending.iter().find(|p| p["target"] == "lead").unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let harmless = pending.iter().find(|p| p["target"] == "helper").unwrap()["id"]
            .as_str()
            .map(str::to_owned);
        assert_eq!(
            notified_refs(&fx, "agent_change").await,
            [None, harmless],
            "Telegram may apply the new job, not the widening it never shows"
        );
        let (s, _) = human(&fx, "POST", &format!("/proposals/{id}/decide"), json!({"apply": true})).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
        assert!(
            inbox.to_string().contains("agent_change"),
            "the other proposal still waits in the inbox: {inbox}"
        );
        let doc = fx
            .st
            .sched
            .db()
            .call(move |c| Ok(agents::doc_of(c, &lead_id)?.unwrap()))
            .await
            .unwrap();
        assert_eq!(
            doc.front.permissions.get("may_merge"),
            Some(&true),
            "a person applied it"
        );
    }

    /// `helper` as a person saved it, listing (and so granted) the new secret `S`.
    async fn helper_with_secret(fx: &Fx) -> String {
        let (s, b) = human(fx, "PUT", "/secrets/S", json!({"value": "v"})).await;
        assert!(s.is_success(), "{b}");
        let id = fx
            .st
            .sched
            .db()
            .call(|c| {
                Ok(c.query_row("SELECT id FROM agents WHERE name='helper'", [], |r| {
                    r.get::<_, String>(0)
                })?)
            })
            .await
            .unwrap();
        let md = "---\nname: helper\nmodel: m\nsecrets: [S]\n---\nold";
        let (s, b) = human(fx, "PUT", &format!("/agents/{id}/agent.md"), json!({"agent_md": md})).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        id
    }

    async fn propose_for_helper(fx: &Fx, md: &str) -> String {
        let (_, v) = call(
            fx,
            &fx.token,
            "propose_agent_change",
            json!({"agent": "helper", "agent_md": md, "reason": "focus"}),
        )
        .await;
        assert!(text(&v).contains("Proposed"), "{v}");
        let (_, props) = human(fx, "GET", "/proposals", Value::Null).await;
        let pending = props.as_array().unwrap().iter().find(|p| p["status"] == "pending");
        pending.unwrap()["id"].as_str().unwrap().to_owned()
    }

    async fn granted(fx: &Fx) -> Vec<String> {
        let (_, list) = human(fx, "GET", "/grants", Value::Null).await;
        list.as_array()
            .unwrap()
            .iter()
            .map(|g| g["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_stale_proposal_cannot_restore_a_revoked_secret() {
        let fx = fx().await;
        add_admin(&fx).await;
        let helper = helper_with_secret(&fx).await;
        let id = propose_for_helper(&fx, "---\nname: helper\nmodel: m\nsecrets: [S]\n---\nNew job").await;
        let (s, _) = human(&fx, "DELETE", &format!("/grants/agent/{helper}/secret/S"), Value::Null).await;
        assert_eq!(s, StatusCode::NO_CONTENT);

        // Confirming S is not enough: the proposal itself is out of date.
        let decide = |id: &str, body: Value| {
            let (uri, fx) = (format!("/proposals/{id}/decide"), &fx);
            async move { human(fx, "POST", &uri, body).await }
        };
        let confirmed = json!({"apply": true, "grants": ["S"]});
        let (s, b) = decide(&id, confirmed.clone()).await;
        assert_eq!(s, StatusCode::CONFLICT, "{b}");
        assert!(granted(&fx).await.is_empty(), "S stays revoked");
        // It can still be cleared from the inbox.
        let (s, b) = decide(&id, json!({"apply": false})).await;
        assert_eq!(s, StatusCode::NO_CONTENT, "{b}");

        // One filed before proposals recorded a revision does not apply either.
        let old = propose_for_helper(&fx, "---\nname: helper\nmodel: m\n---\nOld job").await;
        let row = old.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE proposals SET base_rev=NULL WHERE id=?1", [row])?))
            .await
            .unwrap();
        let (s, b) = decide(&old, confirmed).await;
        assert_eq!(s, StatusCode::CONFLICT, "{b}");
    }

    #[tokio::test]
    async fn approving_a_proposal_grants_only_the_secrets_it_showed() {
        let fx = fx().await;
        add_admin(&fx).await;
        helper_with_secret(&fx).await;
        let id = propose_for_helper(&fx, "---\nname: helper\nmodel: m\nsecrets: [S, B]\n---\nNew job").await;
        let shown = || async { human(&fx, "GET", "/proposals", Value::Null).await.1[0]["grants"].clone() };
        let decide = |body: Value| {
            let uri = format!("/proposals/{id}/decide");
            let fx = &fx;
            async move { human(fx, "POST", &uri, body).await }
        };
        assert_eq!(shown().await, json!([]), "there is no secret B yet");
        // B appears after the approver looked: Apply must not grant it unseen.
        let (s, b) = human(&fx, "PUT", "/secrets/B", json!({"value": "v"})).await;
        assert!(s.is_success(), "{b}");
        let (s, b) = decide(json!({"apply": true, "grants": []})).await;
        assert_eq!(s, StatusCode::CONFLICT, "{b}");
        assert_eq!(granted(&fx).await, ["S"]);
        assert_eq!(shown().await, json!(["B"]));
        let (s, b) = decide(json!({"apply": true, "grants": ["B"]})).await;
        assert_eq!(s, StatusCode::NO_CONTENT, "{b}");
        assert_eq!(granted(&fx).await, ["B", "S"]);
    }

    /// With no agent yet, every listed secret that exists is a new grant.
    #[tokio::test]
    async fn a_proposed_new_agent_shows_the_secrets_it_would_get() {
        let fx = fx().await;
        add_admin(&fx).await;
        let (s, b) = human(&fx, "PUT", "/secrets/S", json!({"value": "v"})).await;
        assert!(s.is_success(), "{b}");
        let lead: String = fx
            .st
            .sched
            .db()
            .call(|c| Ok(c.query_row("SELECT id FROM agents WHERE name='lead'", [], |r| r.get(0))?))
            .await
            .unwrap();
        let md = "---\nname: lead\nmodel: m\nsecrets: [S]\n---\np";
        let (s, b) = human(&fx, "PUT", &format!("/agents/{lead}/agent.md"), json!({"agent_md": md})).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "propose_agent_change",
            json!({"agent": "scribe", "agent_md": "---\nname: scribe\nmodel: m\nsecrets: [S]\n---\nx", "reason": "r"}),
        )
        .await;
        assert!(text(&v).contains("A person decides"), "{v}");
        let (_, props) = human(&fx, "GET", "/proposals", Value::Null).await;
        assert_eq!(props[0]["grants"], json!(["S"]), "{props}");
        let id = props[0]["id"].as_str().unwrap();
        let (s, b) = human(&fx, "POST", &format!("/proposals/{id}/decide"), json!({"apply": true})).await;
        assert_eq!(s, StatusCode::CONFLICT, "{b}");
    }

    #[tokio::test]
    async fn no_one_tap_apply_for_an_agent_looser_than_its_proposer() {
        let fx = fx().await;
        add_admin(&fx).await;
        let helper_id = fx
            .st
            .sched
            .db()
            .call(|c| {
                Ok(c.query_row("SELECT id FROM agents WHERE name='helper'", [], |r| {
                    r.get::<_, String>(0)
                })?)
            })
            .await
            .unwrap();
        let md = |job: &str| format!("---\nname: helper\nmodel: m\npermission_mode: bypass\n---\n{job}");
        let (s, _) = human(
            &fx,
            "PUT",
            &format!("/agents/{helper_id}/agent.md"),
            json!({"agent_md": md("old")}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (_, v) = call(
            &fx,
            &fx.token,
            "propose_agent_change",
            json!({"agent": "helper", "agent_md": md("new"), "reason": "focus"}),
        )
        .await;
        assert!(text(&v).contains("Proposed"), "{v}");
        assert_eq!(
            notified_refs(&fx, "agent_change").await,
            [None],
            "an auto agent's new job for a bypass agent is read before it is applied"
        );
    }

    #[tokio::test]
    async fn a_new_agent_is_always_a_persons_decision() {
        let fx = fx().await;
        let db = fx.st.sched.db().clone();
        let lead_id = db
            .call(|c| Ok(c.query_row("SELECT id FROM agents WHERE name='lead'", [], |r| r.get::<_, String>(0))?))
            .await
            .unwrap();
        let lead_md = "---\nname: lead\nmodel: m\npermissions:\n  may_edit_agents: true\n---\np";
        let (s, _) = human(
            &fx,
            "PUT",
            &format!("/agents/{lead_id}/agent.md"),
            json!({"agent_md": lead_md}),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let propose = |md: &'static str, agent: &'static str| {
            call(
                &fx,
                &fx.token,
                "propose_agent_change",
                json!({"agent": agent, "agent_md": md, "reason": "more hands"}),
            )
        };
        let (_, v) = propose(
            "---\nname: scribe\nmodel: m\npermissions:\n  may_merge: true\n---\nx",
            "scribe",
        )
        .await;
        assert!(text(&v).contains("you lack"), "no rights the proposer lacks: {v}");
        let (_, v) = propose("---\nname: other\nmodel: m\n---\nx", "scribe").await;
        assert!(text(&v).contains("same name"), "{v}");
        let (_, v) = propose(
            "---\nname: scribe\nmodel: m\nreports_to: lead\n---\nWrites docs.",
            "scribe",
        )
        .await;
        assert!(text(&v).contains("A person decides"), "even with may_edit_agents: {v}");
        let (_, props) = human(&fx, "GET", "/proposals", Value::Null).await;
        let p = &props[0];
        assert_eq!(
            (p["target"].clone(), p["new_agent"].clone()),
            (Value::Null, json!("scribe")),
            "{props}"
        );
        let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
        assert!(inbox.to_string().contains("proposes a new agent scribe"), "{inbox}");
        let id = p["id"].as_str().unwrap().to_owned();
        let (s, _) = human(&fx, "POST", &format!("/proposals/{id}/decide"), json!({"apply": true})).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (scribe_dept, lead_dept) = db
            .call(|c| {
                let dept = |n: &str| {
                    c.query_row("SELECT department_id FROM agents WHERE name=?1", [n], |r| {
                        r.get::<_, String>(0)
                    })
                };
                Ok((dept("scribe")?, dept("lead")?))
            })
            .await
            .unwrap();
        assert_eq!(scribe_dept, lead_dept, "it starts in its proposer's department");
    }

    #[tokio::test]
    async fn send_mail_only_drafts_for_a_person() {
        let fx = fx().await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "send_mail",
            json!({"to": ["kim@example.org"], "subject": "Offer", "body": "Hello Kim"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        assert!(text(&v).contains("draft"));
        let (_, mails) = human(&fx, "GET", "/mails", Value::Null).await;
        assert_eq!(mails[0]["subject"], "Offer", "{mails}");
        assert_eq!(mails[0]["status"], "draft", "nothing goes out without a person");
        let (_, inbox) = human(&fx, "GET", "/inbox", Value::Null).await;
        assert!(inbox.to_string().contains("wants to send a mail"), "{inbox}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "send_mail",
            json!({"to": ["not an address"], "subject": "x"}),
        )
        .await;
        assert_eq!(v["isError"], true, "{v}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "send_mail",
            json!({"to": ["kim@example.org"], "subject": "two\nlines"}),
        )
        .await;
        assert_eq!(v["isError"], true, "headers cannot be smuggled in: {v}");
        let mentioned = mention_run(&fx).await;
        let (_, v) = call(
            &fx,
            &mentioned,
            "send_mail",
            json!({"to": ["kim@example.org"], "subject": "y"}),
        )
        .await;
        assert_eq!(v["isError"], true, "a mentioned agent only answers in the thread: {v}");
    }

    /// A second run of `helper`, started by an @mention on the lead's task.
    pub(crate) async fn mention_run(fx: &Fx) -> String {
        helper_run(fx, "mention").await
    }

    /// A running run of the agent `helper` (not the assignee) on the task; returns its token.
    pub(crate) async fn helper_run(fx: &Fx, trigger: &'static str) -> String {
        let (token, hash) = crate::auth::new_token();
        let t = fx.task.clone();
        fx.st
            .sched
            .db()
            .call(move |c| {
                let helper: String = c.query_row("SELECT id FROM agents WHERE name='helper'", [], |r| r.get(0))?;
                let run = store::enqueue_run(c, &helper, &t, trigger, 1, 0)?.unwrap();
                store::mark_running(c, &run)?;
                c.execute("UPDATE runs SET token_hash=?2 WHERE id=?1", params![run, hash])?;
                Ok(())
            })
            .await
            .unwrap();
        token
    }

    #[tokio::test]
    async fn a_task_with_open_sub_tasks_cannot_be_set_to_done() {
        let fx = fx().await;
        let mut subs = Vec::new();
        for title in ["one", "two"] {
            let (_, v) = call(&fx, &fx.token, "create_subtask", json!({"title": title})).await;
            let sub: Value = serde_json::from_str(&text(&v)).unwrap();
            subs.push(sub["task_id"].as_str().unwrap().to_owned());
        }
        let (_, v) = call(&fx, &fx.token, "set_status", json!({"status": "done"})).await;
        assert_eq!(v["isError"], true, "{v}");
        assert!(
            text(&v).contains("2 open sub-task(s)") && text(&v).contains("without a status"),
            "{v}"
        );
        assert_ne!(task_status(&fx).await, "done");
        // Other statuses stay allowed, and finished or cancelled sub-tasks no longer count.
        let (_, v) = call(&fx, &fx.token, "set_status", json!({"status": "blocked"})).await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "set_status",
            json!({"status": "done", "task_id": subs[0]}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        human(
            &fx,
            "PATCH",
            &format!("/tasks/{}", subs[1]),
            json!({"status": "cancelled"}),
        )
        .await;
        let (_, v) = call(&fx, &fx.token, "set_status", json!({"status": "done"})).await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(task_status(&fx).await, "done");
    }

    #[tokio::test]
    async fn mentioned_agent_may_only_read_and_comment() {
        let fx = fx().await;
        let token = mention_run(&fx).await;
        let (_, v) = call(&fx, &token, "comment", json!({"body": "Here is what I know."})).await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(&fx, &token, "set_status", json!({"status": "done"})).await;
        assert_eq!(v["isError"], true);
        let (_, v) = call(&fx, &token, "create_subtask", json!({"title": "x"})).await;
        assert_eq!(v["isError"], true);
        let (_, v) = call(
            &fx,
            &token,
            "approve",
            json!({"tool_name": "Bash", "input": {"command": "rm -rf /"}}),
        )
        .await;
        assert_eq!(serde_json::from_str::<Value>(&text(&v)).unwrap()["behavior"], "deny");
        let (_, v) = call(&fx, &token, "ask_human", json!({"question": "Which disk?"})).await;
        assert!(text(&v).contains("thread"));
        assert_ne!(
            task_status(&fx).await,
            "blocked",
            "a mentioned agent never blocks someone else's task"
        );
    }

    async fn offered(fx: &Fx, token: &str, tool: &str) -> bool {
        let req = Request::builder()
            .uri("/mcp/tools")
            .header("authorization", format!("Run {token}"))
            .body(Body::empty())
            .unwrap();
        let resp = fx.app.clone().oneshot(req).await.unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let list: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
        list.iter().any(|t| t["name"] == tool)
    }

    #[tokio::test]
    async fn a_mentioned_agent_may_take_over_a_done_task() {
        let fx = fx().await;
        assert!(
            !offered(&fx, &fx.token, "take_over").await,
            "not for the assignee's run"
        );
        let (_, v) = call(&fx, &fx.token, "take_over", json!({})).await;
        assert_eq!(v["isError"], true, "{v}");
        let token = mention_run(&fx).await;
        assert!(
            !offered(&fx, &token, "take_over").await,
            "not while the task is unfinished"
        );
        let (_, v) = call(&fx, &token, "take_over", json!({})).await;
        assert_eq!(v["isError"], true, "{v}");

        fx.st
            .sched
            .db()
            .call(|c| Ok(c.execute("UPDATE tasks SET status='done'", [])?))
            .await
            .unwrap();
        // An agent's comment on a done task changes and wakes nothing (no agent loops).
        let (_, v) = call(&fx, &fx.token, "comment", json!({"body": "@helper over to you"})).await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(task_status(&fx).await, "done");
        assert!(queued_triggers(&fx).await.is_empty());
        assert!(offered(&fx, &token, "take_over").await);
        let (_, v) = call(&fx, &token, "take_over", json!({})).await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(task_status(&fx).await, "open");
        assert_eq!(queued_triggers(&fx).await, ["assignment"]);
        let t = fx.task.clone();
        let assignee: String = fx
            .st
            .sched
            .db()
            .call(move |c| {
                Ok(c.query_row(
                    "SELECT a.name FROM tasks t JOIN agents a ON a.id=t.assignee_agent_id WHERE t.id=?1",
                    [t],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(assignee, "helper");
        let (_, v) = call(&fx, &token, "take_over", json!({})).await;
        assert_eq!(v["isError"], true, "the task is not done any more: {v}");
    }

    #[tokio::test]
    async fn taking_over_lifts_a_mention_that_was_still_waiting() {
        let fx = fx().await;
        let token = mention_run(&fx).await;
        let t = fx.task.clone();
        fx.st
            .sched
            .db()
            .call(move |c| {
                c.execute("UPDATE tasks SET status='done'", [])?;
                let helper: String = c.query_row("SELECT id FROM agents WHERE name='helper'", [], |r| r.get(0))?;
                // A second mention arrived while the first run was still going.
                store::enqueue_run(c, &helper, &t, "mention", 1, 0)?.unwrap();
                Ok(())
            })
            .await
            .unwrap();
        let (_, v) = call(&fx, &token, "take_over", json!({})).await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(queued_triggers(&fx).await, ["assignment"]);
    }

    #[tokio::test]
    async fn approval_for_one_agent_does_not_cover_another() {
        let fx = fx().await;
        let req = json!({"tool_name": "Bash", "input": {"command": "systemctl restart jellyfin"}});
        call(&fx, &fx.token, "approve", req.clone()).await;
        let (_, list) = human(&fx, "GET", "/approvals", Value::Null).await;
        let id = list[0]["id"].as_str().unwrap().to_owned();
        human(&fx, "POST", &format!("/approvals/{id}/decide"), json!({"allow": true})).await;
        // Reassign the task to helper and give helper a running run: the lead's approval must not apply.
        let (token, hash) = crate::auth::new_token();
        let t = fx.task.clone();
        fx.st
            .sched
            .db()
            .call(move |c| {
                let helper: String = c.query_row("SELECT id FROM agents WHERE name='helper'", [], |r| r.get(0))?;
                c.execute("UPDATE tasks SET assignee_agent_id=?2 WHERE id=?1", params![t, helper])?;
                c.execute("UPDATE runs SET status='finished'", [])?;
                let run = store::enqueue_run(c, &helper, &t, "assignment", 1, 0)?.unwrap();
                store::mark_running(c, &run)?;
                c.execute("UPDATE runs SET token_hash=?2 WHERE id=?1", params![run, hash])?;
                Ok(())
            })
            .await
            .unwrap();
        let (_, v) = call(&fx, &token, "approve", req).await;
        assert_eq!(serde_json::from_str::<Value>(&text(&v)).unwrap()["behavior"], "deny");
    }

    #[tokio::test]
    async fn agent_comment_does_not_wake_a_task_waiting_for_a_person() {
        let fx = fx().await;
        call(&fx, &fx.token, "ask_human", json!({"question": "Which disk?"})).await;
        let run = fx.run.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE runs SET status='finished' WHERE id=?1", [run])?))
            .await
            .unwrap();
        let token = mention_run(&fx).await;
        call(&fx, &token, "comment", json!({"body": "I think sdb."})).await;
        assert_eq!(queued_triggers(&fx).await, ["agent_comment"]);
        // The scheduler skips it: the task waits for a person.
        let t = fx.task.clone();
        let task = fx
            .st
            .sched
            .db()
            .call(move |c| Ok(store::get_task(c, &t)?.unwrap()))
            .await
            .unwrap();
        assert_eq!(task.status, "blocked");
    }

    #[tokio::test]
    async fn agent_task_for_person_is_held_until_released() {
        let fx = fx().await;
        human(&fx, "PUT", "/members/lea", json!({"name": "Lea", "role": "member"})).await;
        let (s, _) = human(
            &fx,
            "PUT",
            "/members/bea",
            json!({"name": "Bea", "role": "member", "reports_to": "lea"}),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        // The lead of the task's department decides, not the person's `reports_to`.
        human(&fx, "PATCH", "/departments/general", json!({"lead_user_id": "lea"})).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "create_subtask",
            json!({"title": "Sign the form", "person": "Bea"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let sub: Value = serde_json::from_str(&text(&v)).unwrap();
        let sub = sub["task_id"].as_str().unwrap().to_owned();
        let (_, t) = human(&fx, "GET", &format!("/tasks/{sub}"), Value::Null).await;
        assert_eq!(t["task"]["held"], true);
        // Lea (the team lead) sees the review, Bea sees nothing yet.
        let inbox = |user: &'static str| {
            let app = fx.app.clone();
            async move {
                let req = Request::builder()
                    .uri("/inbox")
                    .header("x-hyperhq-front", "front")
                    .header("x-hyperhq-user-id", user)
                    .header("x-hyperhq-instance-admin", "0")
                    .body(Body::empty())
                    .unwrap();
                let resp = app.oneshot(req).await.unwrap();
                serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap()
            }
        };
        assert_eq!(inbox("lea").await[0]["kind"], "delivery_review");
        assert_eq!(inbox("bea").await, json!([]));
        assert_eq!(
            notified_refs(&fx, "delivery_review").await,
            [Some(sub.clone())],
            "the held task is what Telegram's buttons release"
        );
        let (s, _) = human(&fx, "POST", &format!("/tasks/{sub}/release"), json!({"approve": true})).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert_eq!(inbox("bea").await[0]["kind"], "task_assigned");
        assert_eq!(inbox("lea").await, json!([]), "the review item is resolved");
        // Review after completion (on): when Bea finishes, the lead agent is woken to check it.
        human(&fx, "PUT", "/settings/review_after_completion", json!({"value": "on"})).await;
        human(&fx, "PATCH", &format!("/tasks/{sub}"), json!({"status": "done"})).await;
        let s2 = sub.clone();
        let triggers: Vec<String> = fx
            .st
            .sched
            .db()
            .call(move |c| Ok(store::runs_for_task(c, &s2)?.into_iter().map(|r| r.trigger).collect()))
            .await
            .unwrap();
        assert_eq!(triggers, ["review"]);
        // A rejected task is cancelled like any other: the delegating agent hears its sub-tasks are over.
        let (_, v) = call(
            &fx,
            &fx.token,
            "create_subtask",
            json!({"title": "Second form", "person": "Bea"}),
        )
        .await;
        let sub2: Value = serde_json::from_str(&text(&v)).unwrap();
        let sub2 = sub2["task_id"].as_str().unwrap();
        let (s, _) = human(
            &fx,
            "POST",
            &format!("/tasks/{sub2}/release"),
            json!({"approve": false}),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert!(!queued_triggers(&fx).await.is_empty(), "the parent's agent is woken");
    }

    /// A running run of `agent` (by name) on the fixture's task, and its token.
    async fn run_for(fx: &Fx, agent: &str, trigger: &str) -> String {
        let (token, hash) = crate::auth::new_token();
        let (task, agent, trigger) = (fx.task.clone(), agent.to_owned(), trigger.to_owned());
        fx.st
            .sched
            .db()
            .call(move |c| {
                let a: String = c.query_row("SELECT id FROM agents WHERE name=?1", [&agent], |r| r.get(0))?;
                // The wake may already have queued it (runs are coalesced per agent and task).
                let queued: Option<String> = c
                    .query_row(
                        "SELECT id FROM runs WHERE agent_id=?1 AND task_id=?2 AND status='queued'",
                        params![a, task],
                        |r| r.get(0),
                    )
                    .optional()?;
                let run = match queued {
                    Some(r) => r,
                    None => store::enqueue_run(c, &a, &task, &trigger, 1, 0)?.unwrap(),
                };
                store::mark_running(c, &run)?;
                c.execute("UPDATE runs SET token_hash=?2 WHERE id=?1", params![run, hash])?;
                Ok(())
            })
            .await
            .unwrap();
        token
    }

    #[tokio::test]
    async fn review_gate_holds_an_agents_done_for_the_reviewer() {
        let fx = fx().await;
        human(&fx, "PUT", "/settings/review_gate", json!({"value": "agent:helper"})).await;
        let (_, v) = call(&fx, &fx.token, "set_status", json!({"status": "done"})).await;
        let reply: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(reply["status"], "in_review");
        assert!(
            reply["note"].as_str().unwrap().contains("Nothing more to do"),
            "{reply}"
        );
        assert_eq!(queued_triggers(&fx).await, ["review"]);
        // The reviewer sends it back: open wakes the assignee again.
        let reviewer = run_for(&fx, "helper", "review").await;
        let (_, v) = call(&fx, &reviewer, "set_status", json!({"status": "open"})).await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(task_status(&fx).await, "open");
        // Next round the reviewer approves; its own done passes the gate.
        call(&fx, &fx.token, "set_status", json!({"status": "done"})).await;
        let (_, v) = call(&fx, &reviewer, "set_status", json!({"status": "done"})).await;
        assert_eq!(text(&v), r#"{"status":"done"}"#);
        // A run that only reviews may not reopen other tasks.
        let (_, v) = call(
            &fx,
            &reviewer,
            "set_status",
            json!({"status": "open", "task_id": fx.other_task}),
        )
        .await;
        assert_eq!(v["isError"], true);
    }

    #[tokio::test]
    async fn review_gate_by_an_agent_then_a_person() {
        let fx = fx().await;
        human(
            &fx,
            "PUT",
            "/settings/review_gate",
            json!({"value": "agent:helper+human"}),
        )
        .await;
        call(&fx, &fx.token, "set_status", json!({"status": "done"})).await;
        assert_eq!(queued_triggers(&fx).await, ["review"]);
        let reviewer = run_for(&fx, "helper", "review").await;
        let (_, v) = call(&fx, &reviewer, "set_status", json!({"status": "done"})).await;
        let reply: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(reply["status"], "in_review", "the agent's approval goes on to a person");
        let (_, inbox) = human(&fx, "GET", "/inbox", json!(null)).await;
        assert_eq!(inbox[0]["kind"], "review");
        assert!(inbox[0]["message"].as_str().unwrap().contains("approved"), "{inbox}");
        human(&fx, "PATCH", &format!("/tasks/{}", fx.task), json!({"status": "done"})).await;
        assert_eq!(task_status(&fx).await, "done");
    }

    #[tokio::test]
    async fn review_gate_by_a_person() {
        let fx = fx().await;
        human(&fx, "PUT", "/settings/review_gate", json!({"value": "human"})).await;
        call(&fx, &fx.token, "set_status", json!({"status": "done"})).await;
        assert_eq!(task_status(&fx).await, "in_review");
        let (_, inbox) = human(&fx, "GET", "/inbox", json!(null)).await;
        assert_eq!(inbox[0]["kind"], "review");
        human(&fx, "PATCH", &format!("/tasks/{}", fx.task), json!({"status": "done"})).await;
        assert_eq!(task_status(&fx).await, "done");
        let (_, inbox) = human(&fx, "GET", "/inbox", json!(null)).await;
        assert_eq!(inbox, json!([]), "the review item is resolved");
    }

    #[tokio::test]
    async fn managers_propose_plans_that_a_person_approves() {
        let fx = fx().await;
        human(&fx, "PUT", "/settings/plan_approval", json!({"value": "on"})).await;
        fx.st
            .sched
            .db()
            .call(|c| Ok(c.execute("UPDATE agents SET role='manager' WHERE name='lead'", [])?))
            .await
            .unwrap();
        let (_, v) = call(&fx, &fx.token, "create_subtask", json!({"title": "x"})).await;
        assert!(text(&v).contains("propose_plan"), "{v}");
        let (_, v) = call(
            &fx,
            &fx.token,
            "propose_plan",
            json!({"summary": "s", "steps": [{"title": "a", "after": [0]}]}),
        )
        .await;
        assert_eq!(v["isError"], true, "a step cannot wait for itself");
        let (_, v) = call(
            &fx,
            &fx.token,
            "propose_plan",
            json!({"summary": "s", "steps": [{"title": "a", "person": "Vic"}]}),
        )
        .await;
        assert!(text(&v).contains("no member named"), "a non-member takes no step: {v}");
        human(&fx, "PUT", "/members/vic", json!({"name": "Vic", "role": "member"})).await;
        let (_, p) = human(&fx, "POST", "/projects", json!({"name": "infra"})).await;
        let pid = p["id"].as_str().unwrap().to_owned();
        human(
            &fx,
            "PUT",
            &format!("/projects/{pid}/rights/vic"),
            json!({"right": "read"}),
        )
        .await;
        human(&fx, "PATCH", &format!("/tasks/{}", fx.task), json!({"project_id": pid})).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "propose_plan",
            json!({"summary": "s", "steps": [{"title": "a", "person": "Vic"}]}),
        )
        .await;
        assert!(
            text(&v).contains("may not work on tasks in this project"),
            "read-only in the project takes no step: {v}"
        );
        let plan = json!({"summary": "Split the migration", "steps": [
            {"title": "Export", "assignee": "helper"},
            {"title": "Import", "assignee": "helper", "after": [0]}]});
        let (_, v) = call(&fx, &fx.token, "propose_plan", plan).await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(task_status(&fx).await, "blocked");
        let (_, plans) = human(&fx, "GET", "/plans", json!(null)).await;
        let id = plans[0]["id"].as_str().unwrap().to_owned();
        assert_eq!(plans[0]["status"], "pending");
        let (s, _) = human(&fx, "POST", &format!("/plans/{id}/decide"), json!({"approve": true})).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _) = human(&fx, "POST", &format!("/plans/{id}/decide"), json!({"approve": true})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "decided once");
        let t = fx.task.clone();
        let subs: Vec<(String, i64)> = fx
            .st
            .sched
            .db()
            .call(move |c| {
                let mut q = c.prepare(
                    "SELECT t.title, (SELECT COUNT(*) FROM task_deps d WHERE d.task_id=t.id) FROM tasks t
                     WHERE t.parent_task_id=?1 AND t.created_by_kind='agent' ORDER BY t.created_ms, t.title",
                )?;
                Ok(q.query_map([t], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?)
            })
            .await
            .unwrap();
        assert_eq!(subs, [("Export".to_owned(), 0), ("Import".to_owned(), 1)]);
        assert!(queued_triggers(&fx).await.contains(&"approval".to_owned()));
        let again = json!({"summary": "s", "steps": [{"title": "a"}]});
        let (_, v) = call(&fx, &fx.token, "propose_plan", again).await;
        assert_eq!(v["isError"], true, "{v}");
        assert!(text(&v).contains("under way"), "{v}");
        let (_, plans) = human(&fx, "GET", "/plans", json!(null)).await;
        assert_eq!(
            plans.as_array().unwrap().len(),
            1,
            "no second plan while the first runs"
        );
        let t = fx.task.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE tasks SET status='done' WHERE parent_task_id=?1", [t])?))
            .await
            .unwrap();
        let (_, v) = call(
            &fx,
            &fx.token,
            "propose_plan",
            json!({"summary": "s", "steps": [{"title": "a"}]}),
        )
        .await;
        assert_eq!(v["isError"], false, "a finished plan allows the next one: {v}");
    }

    #[tokio::test]
    async fn gate_requests_end_the_run_and_hand_over_the_credential() {
        let fx = fx().await;
        add_admin(&fx).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "request_approval",
            json!({"action": "ssh:backup", "detail": "rotate key"}),
        )
        .await;
        assert!(text(&v).contains("no such approval gate"), "{v}");
        let (url, seen) = crate::worker::gates::tests::fake_gate().await;
        human(&fx, "PUT", "/secrets/TORWART_TOKEN", json!({"value": "t0ken"})).await;
        let (s, _) = human(
            &fx,
            "PUT",
            "/gates/torwart",
            json!({"name": "torwart", "url": url, "token_secret": "TORWART_TOKEN"}),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (_, v) = call(
            &fx,
            &fx.token,
            "request_approval",
            json!({"action": "ssh:backup", "detail": "rotate key"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        assert_eq!(seen.lock().unwrap()[0]["action"], "ssh:backup");
        assert_eq!(task_status(&fx).await, "blocked");
        // The poll learns the gate allows deciding in HyperHQ; a person approves in the inbox.
        let req = fx
            .st
            .sched
            .db()
            .call(|c| crate::worker::gates::requests(c, true))
            .await
            .unwrap()
            .remove(0);
        assert_eq!(notified_refs(&fx, "gate").await, [Some(req.id.clone())]);
        crate::worker::gates::refresh(&fx.st.sched, req.clone()).await.unwrap();
        // Two people decide at the same moment: the gate hears one decision.
        let uri = format!("/gate-requests/{}/decide", req.id);
        let (one, two) = tokio::join!(
            human(&fx, "POST", &uri, json!({"approve": true})),
            human(&fx, "POST", &uri, json!({"approve": false}))
        );
        let mut got = [one.0, two.0];
        got.sort();
        assert_eq!(
            got,
            [StatusCode::NO_CONTENT, StatusCode::BAD_REQUEST],
            "{one:?} {two:?}"
        );
        let decisions = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v.get("approve").is_some())
            .count();
        assert_eq!(decisions, 1);
        assert!(queued_triggers(&fx).await.contains(&"approval".to_owned()));
        let (_, v) = call(&fx, &fx.token, "get_approval", json!({})).await;
        let out: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(out["state"], "approved");
        assert!(
            !text(&v).contains("short-lived"),
            "the credential never appears in the tool result"
        );
        let file = out["credential"]["file"].as_str().unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), "short-lived");
    }

    #[tokio::test]
    async fn a_removed_gate_ends_its_requests_and_its_token_never_reaches_runs() {
        let fx = fx().await;
        let (url, _seen) = crate::worker::gates::tests::fake_gate().await;
        human(&fx, "PUT", "/secrets/TORWART_TOKEN", json!({"value": "t0ken"})).await;
        human(
            &fx,
            "PUT",
            "/gates/torwart",
            json!({"name": "torwart", "url": url, "token_secret": "TORWART_TOKEN"}),
        )
        .await;
        let (s, _) = human(
            &fx,
            "PUT",
            "/gates/x",
            json!({"name": "x", "url": url, "token_secret": "MAIL_SMTP_URL"}),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "worker-only secrets cannot be a gate token");
        let worker_only = fx
            .st
            .sched
            .db()
            .call(|c| crate::worker::secrets::worker_only(c, "TORWART_TOKEN"))
            .await
            .unwrap();
        assert!(worker_only, "an agent holding the gate token could approve itself");
        call(
            &fx,
            &fx.token,
            "request_approval",
            json!({"action": "ssh:x", "detail": "d"}),
        )
        .await;
        human(&fx, "DELETE", "/gates/torwart", json!(null)).await;
        let req = fx
            .st
            .sched
            .db()
            .call(|c| crate::worker::gates::requests(c, true))
            .await
            .unwrap()
            .remove(0);
        crate::worker::gates::refresh(&fx.st.sched, req).await.unwrap();
        let (_, v) = call(&fx, &fx.token, "get_approval", json!({})).await;
        assert!(text(&v).contains("expired"), "{v}");
        assert!(
            queued_triggers(&fx).await.contains(&"approval".to_owned()),
            "the agent is woken"
        );
    }

    #[tokio::test]
    async fn search_finds_earlier_work_but_not_the_runs_own_task() {
        let fx = fx().await;
        let (own, other) = (fx.task.clone(), fx.other_task.clone());
        fx.st
            .sched
            .db()
            .call(move |c| {
                store::insert_comment(c, &own, "human", None, "quokka in my own thread")?;
                store::insert_comment(c, &other, "human", None, "the quokka export failed")?;
                Ok(())
            })
            .await
            .unwrap();
        let (_, v) = call(&fx, &fx.token, "search", json!({"query": "quok"})).await;
        assert_eq!(v["isError"], false, "{v}");
        let hits: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(hits["comments"].as_array().unwrap().len(), 1, "{hits}");
        assert_eq!(hits["comments"][0]["task_id"], fx.other_task.as_str());
        let snippet = hits["comments"][0]["snippet"].as_str().unwrap();
        assert!(
            snippet.contains("quokka") && !snippet.contains(['\u{2}', '\u{3}']),
            "{snippet:?}"
        );

        let (_, v) = call(&fx, &fx.token, "search", json!({"query": "!!!"})).await;
        assert_eq!(v["isError"], false, "{v}");
        let hits: Value = serde_json::from_str(&text(&v)).unwrap();
        assert_eq!(
            hits,
            json!({"tasks": [], "comments": [], "documents": [], "results": []})
        );
        let (_, v) = call(&fx, &fx.token, "search", json!({"query": "  "})).await;
        assert_eq!(v["isError"], true);
        assert!(text(&v).contains("`query` is required"), "{v}");
    }

    #[tokio::test]
    async fn search_leaves_out_documents_that_are_switched_off() {
        let fx = fx().await;
        let (_, ops) = human(&fx, "POST", "/projects", json!({"name": "ops"})).await;
        let (_, app) = human(&fx, "POST", "/projects", json!({"name": "app"})).await;
        human(&fx, "POST", "/documents", json!({"title": "Company quokka"})).await;
        human(
            &fx,
            "POST",
            "/documents",
            json!({"title": "Ops quokka", "project_id": ops["id"]}),
        )
        .await;
        let titles = async || {
            let (_, v) = call(&fx, &fx.token, "search", json!({"query": "quokka"})).await;
            assert_eq!(v["isError"], false, "{v}");
            let hits: Value = serde_json::from_str(&text(&v)).unwrap();
            let mut t: Vec<String> = hits["documents"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h["title"].as_str().unwrap().to_owned())
                .collect();
            t.sort();
            t
        };
        assert_eq!(titles().await, ["Company quokka", "Ops quokka"]);
        let off = |project: &Value| json!({"value": "off", "project_id": project["id"]});
        human(&fx, "PUT", "/settings/documents", off(&ops)).await;
        assert_eq!(titles().await, ["Company quokka"]);
        // Off in the run's own project: no pages at all.
        let (task, project) = (fx.task.clone(), app["id"].as_str().unwrap().to_owned());
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE tasks SET project_id=?2 WHERE id=?1", params![task, project])?))
            .await
            .unwrap();
        human(&fx, "PUT", "/settings/documents", off(&app)).await;
        assert!(titles().await.is_empty());
    }

    #[tokio::test]
    async fn a_chat_reads_but_does_not_change_work() {
        let fx = fx().await;
        let (token, hash) = crate::auth::new_token();
        fx.st
            .sched
            .db()
            .call(move |c| {
                let a: String = c.query_row("SELECT id FROM agents WHERE name='lead'", [], |r| r.get(0))?;
                c.execute(
                    "INSERT INTO runs(id, agent_id, task_id, kind, trigger, status, attempt, not_before_ms, created_ms, token_hash)
                     VALUES('chat-run', ?1, NULL, 'chat', 'chat', 'running', 1, 0, 0, ?2)",
                    params![a, hash],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let req = Request::builder()
            .uri("/mcp/tools")
            .header("authorization", format!("Run {token}"))
            .body(Body::empty())
            .unwrap();
        let resp = fx.app.clone().oneshot(req).await.unwrap();
        let tools: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let names: Vec<&str> = tools
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["get_task", "get_comments", "search", "approve", "read_knowledge"]
        );
        let (_, v) = call(&fx, &token, "comment", json!({"body": "x", "task_id": fx.task})).await;
        assert!(text(&v).contains("Not available in a chat"), "{v}");
        let (_, v) = call(&fx, &token, "get_task", json!({"task_id": fx.task})).await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(&fx, &token, "read_knowledge", json!({})).await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, v) = call(&fx, &token, "search", json!({"query": "main"})).await;
        assert_eq!(v["isError"], false, "{v}");
        assert!(text(&v).contains(&fx.task), "a chat has no own task to skip: {v}");
        // The company's switch is the chat's own: off there hides every page, whatever a project says.
        let (_, ops) = human(&fx, "POST", "/projects", json!({"name": "ops"})).await;
        let on = json!({"value": "on", "project_id": ops["id"]});
        human(&fx, "PUT", "/settings/documents", on).await;
        human(
            &fx,
            "POST",
            "/documents",
            json!({"title": "Ops handbook", "project_id": ops["id"]}),
        )
        .await;
        let documents = async || {
            let (_, v) = call(&fx, &token, "search", json!({"query": "handbook"})).await;
            let hits: Value = serde_json::from_str(&text(&v)).unwrap();
            hits["documents"].as_array().unwrap().len()
        };
        assert_eq!(documents().await, 1);
        human(&fx, "PUT", "/settings/documents", json!({"value": "off"})).await;
        assert_eq!(documents().await, 0);
        let (_, v) = call(
            &fx,
            &token,
            "approve",
            json!({"tool_name": "Bash", "input": {"command": "rm -rf /"}}),
        )
        .await;
        assert!(text(&v).contains("deny"), "{v}");
        // The hooks never answer in a chat: no card, no pass.
        for hook in ["pre_tool_use", "permission_denied"] {
            let args = json!({"tool_name": "Bash", "tool_input": "{\"command\":\"ls\"}", "reason": "[Block]"});
            let (_, v) = call(&fx, &token, hook, args).await;
            assert_eq!((text(&v).as_str(), &v["isError"]), ("{}", &json!(false)), "{hook}: {v}");
        }
    }

    async fn agent_named(fx: &Fx, name: &str) -> String {
        let (_, agents) = human(fx, "GET", "/agents", Value::Null).await;
        let a = agents.as_array().unwrap().iter().find(|a| a["name"] == name).unwrap();
        a["id"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn only_the_lead_agent_triages() {
        let fx = fx().await;
        // The agent called "lead" leads nothing yet: no inbox tools.
        assert_eq!(call(&fx, &fx.token, "list_inbox", json!({})).await.1["isError"], true);
        let (_, ops) = human(&fx, "POST", "/departments", json!({"name": "Ops"})).await;
        let ops = ops["id"].as_str().unwrap().to_owned();
        let lead = agent_named(&fx, "lead").await;
        human(&fx, "PATCH", "/departments/general", json!({"lead_agent_id": lead})).await;
        // A card in its own inbox, one in Ops' inbox, and an ordinary task of its department.
        let (_, mine) = human(
            &fx,
            "POST",
            "/tasks",
            json!({"title": "for general", "department_id": "general"}),
        )
        .await;
        let (_, theirs) = human(&fx, "POST", "/tasks", json!({"title": "for ops", "department_id": ops})).await;
        let (mine, theirs) = (mine["id"].as_str().unwrap(), theirs["id"].as_str().unwrap());
        let (_, v) = call(&fx, &fx.token, "list_inbox", json!({})).await;
        assert_eq!(
            serde_json::from_str::<Value>(&text(&v)).unwrap(),
            json!([{"task_id": mine, "title": "for general"}])
        );
        let give = |task: &str| json!({"task_id": task, "assignee": "helper"});
        assert_eq!(
            call(&fx, &fx.token, "triage", give(theirs)).await.1["isError"],
            true,
            "another department's card"
        );
        assert_eq!(
            call(&fx, &fx.token, "triage", give(&fx.other_task)).await.1["isError"],
            true,
            "not in the inbox"
        );
        assert_eq!(
            call(&fx, &fx.token, "triage", json!({"task_id": mine})).await.1["isError"],
            true,
            "nobody named"
        );
        let far = json!({"task_id": mine, "person": "boss"});
        assert_eq!(
            call(&fx, &fx.token, "triage", far).await.1["isError"],
            true,
            "not in the department"
        );
        let (_, v) = call(&fx, &fx.token, "triage", give(mine)).await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, t) = human(&fx, "GET", &format!("/tasks/{mine}"), Value::Null).await;
        assert_eq!(
            (t["task"]["triage"].clone(), t["task"]["assignee_agent_id"].clone()),
            (json!(false), json!(agent_named(&fx, "helper").await))
        );
        assert_eq!(
            call(&fx, &fx.token, "triage", give(mine)).await.1["isError"],
            true,
            "already assigned"
        );
    }

    #[tokio::test]
    async fn a_triaging_lead_cannot_close_the_task() {
        let fx = fx().await;
        let token = run_for(&fx, "lead", "triage").await;
        let (_, v) = call(&fx, &token, "set_status", json!({"status": "done"})).await;
        assert_eq!(v["isError"], true, "{v}");
        assert!(text(&v).contains("give the task to someone with triage"), "{v}");
    }

    #[tokio::test]
    async fn agents_hand_work_to_another_department_as_an_approved_sub_task() {
        let fx = fx().await;
        let (_, ops) = human(&fx, "POST", "/departments", json!({"name": "Ops"})).await;
        let ops = ops["id"].clone();
        // With plan approval on, a person sees the handover first, manager or not.
        human(&fx, "PUT", "/settings/plan_approval", json!({"value": "on"})).await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "create_subtask",
            json!({"title": "Provision", "department": "Ops"}),
        )
        .await;
        assert_eq!(v["isError"], true);
        assert!(text(&v).contains("propose_plan"), "{v}");
        let (_, v) = call(&fx, &fx.token, "create_subtask", json!({"title": "Own work"})).await;
        assert_eq!(v["isError"], false, "inside the department nothing changes: {v}");
        let plan = |d: &str| json!({"summary": "s", "steps": [{"title": "Provision", "department": d}]});
        assert_eq!(
            call(&fx, &fx.token, "propose_plan", plan("Nope")).await.1["isError"],
            true
        );
        let (_, v) = call(&fx, &fx.token, "propose_plan", plan("Ops")).await;
        assert_eq!(v["isError"], false, "{v}");
        let (_, plans) = human(&fx, "GET", "/plans", json!(null)).await;
        let id = plans[0]["id"].as_str().unwrap().to_owned();
        let (s, _) = human(&fx, "POST", &format!("/plans/{id}/decide"), json!({"approve": true})).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (_, tasks) = human(&fx, "GET", "/tasks", Value::Null).await;
        let child = tasks
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["title"] == "Provision")
            .unwrap()
            .clone();
        assert_eq!(
            (child["department_id"].clone(), child["triage"].clone()),
            (ops.clone(), json!(true))
        );
        assert_eq!(child["parent_task_id"], json!(fx.task));
        let (_, parent) = human(&fx, "GET", &format!("/tasks/{}", fx.task), Value::Null).await;
        assert_eq!(
            parent["task"]["department_id"], "general",
            "the parent stays with its department"
        );
        // With plan approval off the sub-task goes straight to the other inbox.
        human(&fx, "PUT", "/settings/plan_approval", json!({"value": "off"})).await;
        human(
            &fx,
            "PATCH",
            &format!("/tasks/{}", fx.task),
            json!({"status": "in_progress"}),
        )
        .await;
        let (_, v) = call(
            &fx,
            &fx.token,
            "create_subtask",
            json!({"title": "Direct", "department": "Ops"}),
        )
        .await;
        assert_eq!(v["isError"], false, "{v}");
        let sub: Value = serde_json::from_str(&text(&v)).unwrap();
        let (_, t) = human(
            &fx,
            "GET",
            &format!("/tasks/{}", sub["task_id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
        assert_eq!(
            (t["task"]["department_id"].clone(), t["task"]["triage"].clone()),
            (ops, json!(true))
        );
        assert_eq!(
            call(
                &fx,
                &fx.token,
                "create_subtask",
                json!({"title": "x", "department": "Nope"})
            )
            .await
            .1["isError"],
            true
        );
    }
}
