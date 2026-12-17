//! Permission prompts of the claude CLI: a person decides a tool call on a card; the decision
//! matches later calls by their target and hands back the input the person saw.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::api::{ApiResult, WorkerState, db};
use super::audit::Who;
use super::mcp::{RunCaller, ask_human, cli_choices};
use super::scheduler::Scheduler;
use super::store::{self, PermissionMode};
use crate::db::{new_id, now_ms};
use crate::run::outcome::StopReason;

pub const APPROVAL_TTL_MS: i64 = 24 * 3_600_000;
/// Lines, characters per field and total bytes (plus one line) of the wake note: it must fit the
/// briefing (`BRIEFING_CAP`, 32 KiB).
const WAKE_ROWS: i64 = 20;
const WAKE_CHARS: usize = 200;
const WAKE_BYTES: usize = 4096;

/// What a decision is about. The agent is part of the key: an approval given to one agent never
/// lets another agent do the same thing. serde_json maps keep keys sorted, so equal inputs give
/// equal keys.
pub fn target_key(agent_id: &str, tool: &str, input: &Value) -> String {
    let target = match tool {
        // The free-text `description` changes from call to call; it does not change what runs.
        "Bash" => json!([input["command"], input["run_in_background"], input["timeout"]]),
        "Edit" | "Write" => input["file_path"].clone(),
        "NotebookEdit" => input["notebook_path"].clone(),
        _ => input.clone(),
    };
    crate::auth::sha256_hex(&format!("{agent_id}\n{tool}\n{target}"))
}

/// Decisions about file contents count once: the next change to the file is other content.
pub fn single_use(tool: &str) -> bool {
    matches!(tool, "Edit" | "Write" | "NotebookEdit")
}

pub enum Filed {
    /// The stored input: exactly what the person saw.
    Allowed(Value),
    Denied(Option<String>),
    /// The approval id.
    Pending(String),
}

pub enum Pass {
    /// The stored input.
    Allow(Value),
    /// The person's reason.
    Deny(Option<String>),
}

struct Row {
    id: String,
    status: String,
    reason: Option<String>,
    input: Value,
}

/// Whether handing out this decision uses it up: a file change is other content next time, and an
/// allowed command may do something else when run again. A "no" to a command holds for its day.
fn counts_once(tool: &str, status: &str) -> bool {
    single_use(tool) || (tool == "Bash" && status == "allowed")
}

/// The row this call matches, without marking it used. A decision older than a day, or a spent
/// command allowance, loses its key and counts as absent; the row stays for the timeline and
/// `GET /approvals`.
fn find(c: &Connection, caller: &RunCaller, tool: &str, input: &Value) -> anyhow::Result<Option<Row>> {
    let key = target_key(&caller.agent_id, tool, input);
    let row = c
        .query_row(
            "SELECT id, status, reason, COALESCE(decided_ms, 0), input, used_ms IS NOT NULL FROM approvals
             WHERE task_id=?1 AND key=?2 AND id NOT IN (SELECT id FROM sudo_commands)",
            params![caller.task_id, key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((id, status, reason, decided, stored, used)) = row else {
        return Ok(None);
    };
    let expired = status != "pending" && now_ms() - decided > APPROVAL_TTL_MS;
    // Used and still keyed: a command row of an earlier build.
    if expired || (used && counts_once(tool, &status)) {
        free_key(c, &id)?;
        return Ok(None);
    }
    let input = serde_json::from_str(&stored)?;
    Ok(Some(Row {
        id,
        status,
        reason,
        input,
    }))
}

fn free_key(c: &Connection, id: &str) -> anyhow::Result<()> {
    c.execute("UPDATE approvals SET key = key || ':' || id WHERE id=?1", [id])?;
    Ok(())
}

/// The id the CLI gives one tool call, in its hooks and in its permission prompt. An older CLI may
/// leave the hook's placeholder empty or as it is.
fn call_id(args: &Value) -> Option<&str> {
    args.get("tool_use_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && !id.starts_with("${"))
}

/// The key of a yes the hook spent, so that the same call's permission prompt (an `ask` rule wins
/// over the hook) still gets it. `call` is the call's id, or its target where there is none.
fn call_key(run_id: &str, call: &str) -> String {
    format!("call:{run_id}:{call}")
}

/// Takes a kept yes off its `call_key`: no prompt gets it any more.
fn drop_kept(c: &Connection, key: &str) -> anyhow::Result<()> {
    c.execute("UPDATE approvals SET key = key || ':' || id WHERE key=?1", [key])?;
    Ok(())
}

/// The yes the hook spent on this very call, handed to its permission prompt once.
fn redeem(
    c: &Connection,
    caller: &RunCaller,
    tool: &str,
    input: &Value,
    call: Option<&str>,
) -> anyhow::Result<Option<Value>> {
    let target = target_key(&caller.agent_id, tool, input);
    for call in call.into_iter().chain([target.as_str()]) {
        let row: Option<(String, String)> = c
            .query_row(
                "SELECT id, input FROM approvals WHERE task_id=?1 AND key=?2 AND tool_name=?3",
                params![caller.task_id, call_key(&caller.run_id, call), tool],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((id, stored)) = row {
            free_key(c, &id)?;
            return Ok(Some(serde_json::from_str(&stored)?));
        }
    }
    Ok(None)
}

/// Hands a decided row's decision out: marks it used, and a row that counts once then counts as
/// absent. `keep_for` is the `call_key` a hook spends it on.
fn deliver(c: &Connection, row: Row, tool: &str, keep_for: Option<&str>) -> anyhow::Result<Pass> {
    c.execute(
        "UPDATE approvals SET used_ms=COALESCE(used_ms, ?2) WHERE id=?1",
        params![row.id, now_ms()],
    )?;
    if counts_once(tool, &row.status) {
        match keep_for.filter(|_| row.status == "allowed") {
            Some(key) => {
                // At most one row per call; one left by a call without a prompt gives way.
                drop_kept(c, key)?;
                c.execute("UPDATE approvals SET key=?2 WHERE id=?1", params![row.id, key])?;
            }
            None => free_key(c, &row.id)?,
        }
    }
    Ok(if row.status == "allowed" {
        Pass::Allow(row.input)
    } else {
        Pass::Deny(row.reason)
    })
}

/// Finds the decision for this call or files a new card. Delivering a decision sets `used_ms`.
pub fn file(
    c: &mut Connection,
    caller: &RunCaller,
    tool: &str,
    input: &Value,
    blocked_by: Option<&str>,
) -> anyhow::Result<Filed> {
    let tx = c.transaction()?;
    match find(&tx, caller, tool, input)? {
        Some(row) if row.status != "pending" => {
            let pass = deliver(&tx, row, tool, None)?;
            tx.commit()?;
            return Ok(match pass {
                Pass::Allow(v) => Filed::Allowed(v),
                Pass::Deny(r) => Filed::Denied(r),
            });
        }
        // A pending card for other content holds no decision: replace it, so a yes never covers
        // content the person did not see.
        Some(row) if single_use(tool) && row.input != *input => {
            tx.execute("DELETE FROM approvals WHERE id=?1", [&row.id])?;
        }
        Some(row) => return Ok(Filed::Pending(row.id)),
        None => {}
    }
    let id = new_id();
    let stored = input.to_string();
    tx.execute(
        "INSERT INTO approvals(id, task_id, agent_id, run_id, key, tool_name, input, status, created_ms, blocked_by)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9)",
        params![
            id,
            caller.task_id,
            caller.agent_id,
            caller.run_id,
            target_key(&caller.agent_id, tool, input),
            tool,
            stored,
            now_ms(),
            blocked_by
        ],
    )?;
    let summary: String = stored.chars().take(300).collect();
    // Buttons only for a request the message shows in full: Allow must not cover an unseen tail.
    let whole = summary.len() == stored.len();
    let who = &caller.agent_name;
    let message = match blocked_by {
        Some(_) => format!("{who} was blocked by auto mode and wants to use {tool}: {summary}"),
        None => format!("{who} wants to use {tool}: {summary}"),
    };
    store::upsert_inbox_ref(
        &tx,
        "approval",
        Some(&caller.task_id),
        Some(&caller.run_id),
        whole.then_some(id.as_str()),
        &message,
    )?;
    tx.commit()?;
    Ok(Filed::Pending(id))
}

/// The decision matching this call, marked used. Never files a card.
pub fn take(
    c: &mut Connection,
    caller: &RunCaller,
    tool: &str,
    input: &Value,
    call: Option<&str>,
) -> anyhow::Result<Option<Pass>> {
    let target = target_key(&caller.agent_id, tool, input);
    let keep_for = call_key(&caller.run_id, call.unwrap_or(&target));
    let tx = c.transaction()?;
    // Without ids a kept yes is told apart by its target only. A call's prompt comes before the
    // next hook for that target, so one still kept here has had its chance.
    if call.is_none() {
        drop_kept(&tx, &keep_for)?;
    }
    let pass = match find(&tx, caller, tool, input)? {
        Some(row) if row.status != "pending" => Some(deliver(&tx, row, tool, Some(&keep_for))?),
        _ => None,
    };
    tx.commit()?;
    Ok(pass)
}

/// The "- Bash `cmd`: allowed" / "…: denied (reason)" lines for the wake note; empty if nothing
/// is decided and unused.
pub fn wake_list(c: &Connection, task_id: &str, agent_id: &str) -> anyhow::Result<String> {
    let mut q = c.prepare(
        "SELECT tool_name, input, status, reason FROM approvals
         WHERE task_id=?1 AND agent_id=?2 AND status<>'pending' AND used_ms IS NULL AND decided_ms>?3
           AND id NOT IN (SELECT id FROM sudo_commands)
         ORDER BY decided_ms LIMIT ?4",
    )?;
    let rows = q.query_map(params![task_id, agent_id, now_ms() - APPROVAL_TTL_MS, WAKE_ROWS], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    let cut = |s: &str| s.chars().take(WAKE_CHARS).collect::<String>();
    let mut out = String::new();
    for row in rows {
        let (tool, input, status, reason) = row?;
        let v: Value = serde_json::from_str(&input).unwrap_or_default();
        let target = match tool.as_str() {
            "Bash" => v["command"].as_str().map(str::to_owned),
            "Edit" | "Write" => v["file_path"].as_str().map(str::to_owned),
            "NotebookEdit" => v["notebook_path"].as_str().map(str::to_owned),
            _ => None,
        }
        .unwrap_or(input);
        let verdict = match (status.as_str(), reason.filter(|r| !r.trim().is_empty())) {
            ("allowed", _) => "allowed".to_owned(),
            (_, Some(r)) => format!("denied ({})", cut(&r)),
            _ => "denied".to_owned(),
        };
        out.push_str(&format!("- {} `{}`: {verdict}\n", cut(&tool), cut(&target)));
        if out.len() > WAKE_BYTES {
            break;
        }
    }
    Ok(out)
}

/// The permission-prompt tool. Answers in the CLI's format: `{"behavior":"allow","updatedInput":…}`
/// or `{"behavior":"deny","message":…}`.
pub async fn approve(st: &WorkerState, caller: &RunCaller, args: Value) -> ApiResult<Value> {
    let tool = args.get("tool_name").and_then(Value::as_str).unwrap_or("").to_owned();
    let input = args.get("input").cloned().unwrap_or(json!({}));
    let deny = |m: &str| Ok(json!(json!({"behavior": "deny", "message": m}).to_string()));
    if tool == "AskUserQuestion" {
        // Questions a person must answer go the same way as `ask_human`.
        let questions = input["questions"].as_array().map_or(&[][..], Vec::as_slice);
        let text: Vec<&str> = questions.iter().filter_map(|q| q["question"].as_str()).collect();
        let reply = ask_human(st, caller, text.join(" / "), cli_choices(questions)).await?;
        return deny(reply.as_str().unwrap_or("Question recorded."));
    }
    if caller.not_assignee() {
        return deny("This task is not yours to work on; ask its assignee or a person in a comment instead.");
    }
    let call = call_id(&args).map(str::to_owned);
    let c2 = caller.clone();
    let (filed, manual) = db(st, move |c| {
        let manual =
            store::get_agent(c, &c2.agent_id)?.is_some_and(|a| a.config.permission_mode == PermissionMode::Manual);
        let filed = match redeem(c, &c2, &tool, &input, call.as_deref())? {
            Some(stored) => Filed::Allowed(stored),
            None => file(c, &c2, &tool, &input, None)?,
        };
        match &filed {
            // The call waits for the person, so their decision wakes nobody (`waiting`).
            Filed::Pending(id) if manual => {
                c.execute(
                    "UPDATE approvals SET waiting_run=?2 WHERE id=?1",
                    params![id, c2.run_id],
                )?;
            }
            // New, or hit again while waiting (e.g. after a wake): the task waits for a person.
            Filed::Pending(_) => block(c, &c2)?,
            _ => {}
        }
        Ok((filed, manual))
    })
    .await?;
    let parked = "This needs a person's approval. It is in their inbox; stop now, this run ends and you will be woken with the decision.";
    let filed = match filed {
        Filed::Pending(id) if manual => {
            // A task of its own: a dropped connection must not leave the request half parked.
            let waiting = tokio::spawn(wait(st.sched.clone(), caller.clone(), id, st.sudo_wait));
            match waiting.await.map_err(anyhow::Error::from)?? {
                Step::Answer(Pass::Allow(v)) => Filed::Allowed(v),
                Step::Answer(Pass::Deny(r)) => Filed::Denied(r),
                // `wait` has stopped the run if it is the one that gave up.
                Step::Wait | Step::Parked | Step::Unanswered => return deny(parked),
            }
        }
        f => f,
    };
    match filed {
        Filed::Allowed(stored) => Ok(json!(json!({"behavior": "allow", "updatedInput": stored}).to_string())),
        Filed::Denied(reason) => deny(format!("A person denied this. {}", reason.unwrap_or_default()).trim()),
        Filed::Pending(_) => {
            st.sched.stop_run_soon(caller.run_id.clone(), StopReason::WaitingHuman);
            deny(parked)
        }
    }
}

/// Where a waiting `approve` call stands.
enum Step {
    Wait,
    /// Decided in time: the call's answer.
    Answer(Pass),
    /// The call no longer waits for it: a decision reaches the agent as a wake.
    Parked,
    /// Nobody decided in time: this call parked its run's requests, and the run must stop.
    Unanswered,
}

/// Moves a waiting request on as far as it goes now. One transaction, so a decision is either
/// this call's answer or (via `park` or `decide_approval`) a wake, never both or neither.
/// `stopping`: a stop of the run was requested; it counts as ended.
fn step(c: &mut Connection, caller: &RunCaller, id: &str, late: bool, stopping: bool) -> anyhow::Result<Step> {
    let tx = c.transaction()?;
    let row = tx
        .query_row(
            "SELECT status, reason, input, tool_name, waiting_run FROM approvals WHERE id=?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?;
    let alive = !stopping
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM runs WHERE id=?1 AND status='running')",
            [&caller.run_id],
            |r| r.get::<_, bool>(0),
        )?;
    let out = match row {
        Some((status, reason, input, tool, waiting)) if waiting.as_deref() == Some(caller.run_id.as_str()) => {
            if !alive {
                park(&tx, caller)?;
                Step::Parked
            } else if status != "pending" {
                tx.execute("UPDATE approvals SET waiting_run=NULL WHERE id=?1", [id])?;
                let row = Row {
                    id: id.to_owned(),
                    status,
                    reason,
                    input: serde_json::from_str(&input)?,
                };
                Step::Answer(deliver(&tx, row, &tool, None)?)
            } else if late {
                park(&tx, caller)?;
                Step::Unanswered
            } else {
                Step::Wait
            }
        }
        // Parked by another prompt of this run, decided while nobody waited (which woke the agent),
        // or replaced by a card for newer content.
        _ => Step::Parked,
    };
    tx.commit()?;
    Ok(out)
}

/// No call of this run waits any more: a decision nobody was told wakes the agent, and a pending
/// card blocks the task until a person decides (which then wakes it).
fn park(c: &Connection, caller: &RunCaller) -> anyhow::Result<()> {
    let any = |status: &str| -> anyhow::Result<bool> {
        Ok(c.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM approvals WHERE waiting_run=?1 AND status {status})"),
            [&caller.run_id],
            |r| r.get(0),
        )?)
    };
    let (decided, pending) = (any("<> 'pending'")?, any("= 'pending'")?);
    c.execute(
        "UPDATE approvals SET waiting_run=NULL WHERE waiting_run=?1",
        [&caller.run_id],
    )?;
    if decided {
        store::enqueue_run(c, &caller.agent_id, &caller.task_id, "approval", 1, now_ms())?;
    }
    if pending {
        block(c, caller)?;
    }
    Ok(())
}

/// Blocks the task until a person decides. A closed task stays closed.
fn block(c: &Connection, caller: &RunCaller) -> anyhow::Result<()> {
    let closed: bool = c.query_row(
        "SELECT status IN ('done', 'cancelled') FROM tasks WHERE id=?1",
        [&caller.task_id],
        |r| r.get(0),
    )?;
    if !closed {
        store::set_task_status(c, caller.actor().who(), &caller.task_id, "blocked")?;
    }
    Ok(())
}

/// Waits until a person decides `id`, the wait ends or the run does.
async fn wait(sched: Arc<Scheduler>, caller: RunCaller, id: String, limit: Duration) -> anyhow::Result<Step> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let woken = sched.sudo_wake.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        let late = tokio::time::Instant::now() >= deadline;
        let (me, aid, s) = (caller.clone(), id.clone(), sched.clone());
        // The flag is read inside the transaction, in the same order as `decide_approval` reads it.
        let now = sched
            .db()
            .call(move |c| step(c, &me, &aid, late, s.is_stopping(&me.run_id)))
            .await?;
        match now {
            Step::Wait => {}
            Step::Unanswered => {
                // Here, not in `approve`, which ends with its connection: a parked request must
                // never leave its run going. The other waiting calls of the run answer now.
                sched.stop_run_soon(caller.run_id.clone(), StopReason::WaitingHuman);
                sched.sudo_wake.notify_waiters();
                sched.poke();
                return Ok(now);
            }
            _ => {
                sched.poke();
                return Ok(now);
            }
        }
        // The run's end does not wake this, so it looks again every second.
        let next = deadline.min(tokio::time::Instant::now() + Duration::from_secs(1));
        let _ = tokio::time::timeout_at(next, woken).await;
    }
}

/// Whether a call of a running run waits for the decision on `id` (which then needs no wake).
/// A run whose stop was requested no longer counts.
pub fn waiting(c: &Connection, id: &str, sched: &Scheduler) -> anyhow::Result<bool> {
    let run: Option<String> = c
        .query_row(
            "SELECT a.waiting_run FROM approvals a JOIN runs r ON r.id=a.waiting_run
             WHERE a.id=?1 AND r.status='running'",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(run.is_some_and(|r| !sched.is_stopping(&r)))
}

/// Denials of auto mode that carry no verdict: they file no card.
const NO_VERDICT: [&str; 2] = ["Auto mode could not evaluate this action", "Classifier unavailable"];

/// The hook's call: tool name and input. The CLI sends `tool_input` as a JSON string.
fn hook_call(args: &Value) -> Option<(String, Value)> {
    let tool = args.get("tool_name")?.as_str()?.to_owned();
    let input = match args.get("tool_input")? {
        Value::String(s) => serde_json::from_str(s).ok()?,
        v => v.clone(),
    };
    // Targets are read from an object; anything else would match calls by a missing field.
    input.is_object().then_some((tool, input))
}

/// A blocked call that does not parse: its card shows the raw data under a tool name no call
/// has, and its key is freed once filed, so a yes on it makes nothing runnable.
fn unreadable(args: &Value) -> (String, Value) {
    let tool = args.get("tool_name").and_then(Value::as_str).unwrap_or("unknown tool");
    let raw = args.get("tool_input").cloned().unwrap_or(Value::Null);
    (
        format!("{tool} (unreadable; a yes runs nothing)"),
        json!({"tool_input": raw}),
    )
}

/// `PreToolUse`: {"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow","updatedInput":…}},
/// or "deny" with "permissionDecisionReason" for a denied call, or {}.
pub async fn pre_tool_use(st: &WorkerState, caller: &RunCaller, args: Value) -> ApiResult<Value> {
    let Some((tool, input)) = hook_call(&args).filter(|_| !caller.chat && !caller.not_assignee()) else {
        return Ok(json!({}));
    };
    let call = call_id(&args).map(str::to_owned);
    let c2 = caller.clone();
    let pass = db(st, move |c| Ok(take(c, &c2, &tool, &input, call.as_deref())?)).await?;
    let out = match pass {
        // Only the stored input runs: exactly what the person saw.
        Some(Pass::Allow(stored)) => {
            json!({"hookEventName": "PreToolUse", "permissionDecision": "allow", "updatedInput": stored})
        }
        Some(Pass::Deny(reason)) => json!({"hookEventName": "PreToolUse", "permissionDecision": "deny",
            "permissionDecisionReason": format!("A person denied this. {}", reason.unwrap_or_default()).trim()}),
        None => return Ok(json!({})),
    };
    Ok(json!({ "hookSpecificOutput": out }))
}

/// `PermissionDenied`: files a card and lets the run go on; the CLI gives the agent the reason.
/// The task waits for the card only if the run ends without the agent closing it
/// (`settle_blocks`). Answers {}.
pub async fn permission_denied(st: &WorkerState, caller: &RunCaller, args: Value) -> ApiResult<Value> {
    let reason = args.get("reason").and_then(Value::as_str).unwrap_or("").to_owned();
    if caller.chat || caller.not_assignee() || NO_VERDICT.iter().any(|p| reason.starts_with(p)) {
        return Ok(json!({}));
    }
    // Any other block files a card, even one the CLI sent incomplete.
    let reason = if reason.trim().is_empty() {
        "Auto mode gave no reason.".to_owned()
    } else {
        reason
    };
    let (tool, input, readable) = match hook_call(&args) {
        Some((tool, input)) => (tool, input, true),
        None => {
            let (tool, input) = unreadable(&args);
            (tool, input, false)
        }
    };
    let c2 = caller.clone();
    db(st, move |c| {
        // A decided call is left alone: this hook hands nothing to the CLI, so delivering here
        // would use up a one-time allowance without running it.
        if readable && find(c, &c2, &tool, &input)?.is_some_and(|r| r.status != "pending") {
            return Ok(());
        }
        if let (false, Filed::Pending(id)) = (readable, file(c, &c2, &tool, &input, Some(&reason))?) {
            free_key(c, &id)?;
        }
        Ok(())
    })
    .await?;
    Ok(json!({}))
}

/// The end of a run that went on past a block by auto mode, with its card still pending: a task
/// the agent left open waits for the person (whose yes wakes it); a task it closed did without,
/// and the card is withdrawn.
pub fn settle_blocks(c: &Connection, run_id: &str, task_id: &str) -> anyhow::Result<()> {
    let left: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM approvals WHERE run_id=?1 AND status='pending' AND blocked_by IS NOT NULL)",
        [run_id],
        |r| r.get(0),
    )?;
    if !left {
        return Ok(());
    }
    let status: String = c.query_row("SELECT status FROM tasks WHERE id=?1", [task_id], |r| r.get(0))?;
    match status.as_str() {
        "in_progress" => store::set_task_status(c, Who::SYSTEM, task_id, "blocked")?,
        "done" | "cancelled" => {
            c.execute(
                "DELETE FROM approvals WHERE run_id=?1 AND status='pending' AND blocked_by IS NOT NULL",
                [run_id],
            )?;
            let pending: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM approvals WHERE task_id=?1 AND status='pending'
                               AND id NOT IN (SELECT id FROM sudo_commands))",
                [task_id],
                |r| r.get(0),
            )?;
            if !pending {
                c.execute(
                    "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='approval' AND resolved_ms IS NULL",
                    params![task_id, now_ms()],
                )?;
            }
        }
        // The agent set a status itself (blocked, in review): the card stays for the person.
        _ => {}
    }
    Ok(())
}

/// Adds the hooks a task run needs: `PermissionDenied` turns an auto mode block into a card,
/// `PreToolUse` hands out decisions that still apply.
pub fn add_hooks(settings: &mut Value, mode: PermissionMode, has_decisions: bool) {
    let hook = |tool: &str, input: Value| json!([{"matcher": "*", "hooks": [{"type": "mcp_tool", "server": "hyperhq", "tool": tool, "input": input}]}]);
    let mut hooks = serde_json::Map::new();
    if has_decisions {
        hooks.insert(
            "PreToolUse".into(),
            hook(
                "pre_tool_use",
                json!({"tool_name": "${tool_name}", "tool_input": "${tool_input}", "tool_use_id": "${tool_use_id}"}),
            ),
        );
    }
    if mode == PermissionMode::Auto {
        hooks.insert(
            "PermissionDenied".into(),
            hook(
                "permission_denied",
                json!({"tool_name": "${tool_name}", "tool_input": "${tool_input}", "reason": "${reason}"}),
            ),
        );
    }
    if !hooks.is_empty() {
        settings["hooks"] = Value::Object(hooks);
    }
}

/// Whether this agent has a decision on this task that `pre_tool_use` could still hand out.
pub fn has_decisions(c: &Connection, task_id: &str, agent_id: &str) -> anyhow::Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM approvals WHERE task_id=?1 AND agent_id=?2 AND status<>'pending'
           AND id NOT IN (SELECT id FROM sudo_commands)
           AND decided_ms>?3
           AND (used_ms IS NULL OR NOT (tool_name IN ('Edit', 'Write', 'NotebookEdit')
                OR (tool_name='Bash' AND status='allowed'))))",
        params![task_id, agent_id, now_ms() - APPROVAL_TTL_MS],
        |r| r.get(0),
    )?)
}

/// A file yes that the woken run did not use ends with it: applied later it could overwrite newer
/// work. A woken run is one that started after the decision. `used_ms` takes the row out of the
/// wake note.
pub fn lapse(c: &Connection, run_id: &str) -> anyhow::Result<()> {
    c.execute(
        "UPDATE approvals SET used_ms=?2, key = key || ':' || id
         WHERE status='allowed' AND used_ms IS NULL AND tool_name IN ('Edit', 'Write', 'NotebookEdit')
           AND EXISTS(SELECT 1 FROM runs r WHERE r.id=?1 AND r.task_id=approvals.task_id
                      AND r.agent_id=approvals.agent_id AND r.started_ms>=approvals.decided_ms)",
        params![run_id, now_ms()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::mcp::tests::{
        Fx, call, fx_with, helper_run, human, mention_run, queued_triggers, task_status, text,
    };
    use axum::http::StatusCode;
    use rusqlite::params;
    use std::time::Duration;

    async fn ask(fx: &Fx, token: &str, tool: &str, input: Value) -> Value {
        let (_, v) = call(fx, token, "approve", json!({"tool_name": tool, "input": input})).await;
        serde_json::from_str(&text(&v)).unwrap()
    }

    async fn approvals(fx: &Fx) -> Vec<Value> {
        human(fx, "GET", "/approvals", Value::Null)
            .await
            .1
            .as_array()
            .unwrap()
            .clone()
    }

    /// The pending card's id.
    async fn pending(fx: &Fx) -> String {
        let list = approvals(fx).await;
        let p: Vec<&Value> = list.iter().filter(|a| a["status"] == "pending").collect();
        assert_eq!(p.len(), 1, "{list:?}");
        p[0]["id"].as_str().unwrap().to_owned()
    }

    async fn decide(fx: &Fx, id: &str, allow: bool) -> String {
        decide_with(fx, id, allow, "no").await
    }

    /// Finishes the run, decides `id` and starts the woken run; returns its token.
    async fn decide_with(fx: &Fx, id: &str, allow: bool, reason: &str) -> String {
        let task = fx.task.clone();
        fx.st
            .sched
            .db()
            .call(move |c| {
                Ok(c.execute(
                    "UPDATE runs SET status='finished' WHERE task_id=?1 AND status='running'",
                    [task],
                )?)
            })
            .await
            .unwrap();
        let (s, _) = human(
            fx,
            "POST",
            &format!("/approvals/{id}/decide"),
            json!({"allow": allow, "reason": reason}),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (token, hash) = crate::auth::new_token();
        let task = fx.task.clone();
        fx.st
            .sched
            .db()
            .call(move |c| {
                let run: String = c.query_row(
                    "SELECT id FROM runs WHERE task_id=?1 AND status='queued'",
                    [task],
                    |r| r.get(0),
                )?;
                store::mark_running(c, &run)?;
                c.execute("UPDATE runs SET token_hash=?2 WHERE id=?1", params![run, hash])?;
                Ok(())
            })
            .await
            .unwrap();
        token
    }

    async fn fx() -> Fx {
        fx_with(Duration::from_secs(30)).await
    }

    #[tokio::test]
    async fn bash_matches_without_the_description() {
        let fx = fx().await;
        ask(
            &fx,
            &fx.token,
            "Bash",
            json!({"command": "rm -rf x", "description": "one"}),
        )
        .await;
        let token = decide(&fx, &pending(&fx).await, true).await;
        let a = ask(
            &fx,
            &token,
            "Bash",
            json!({"command": "rm -rf x", "description": "two"}),
        )
        .await;
        assert_eq!(a["behavior"], "allow", "{a}");
        assert_eq!(a["updatedInput"]["description"], "one");
        assert_eq!(approvals(&fx).await.len(), 1);
    }

    #[tokio::test]
    async fn a_write_gets_the_stored_content_once() {
        let fx = fx().await;
        ask(&fx, &fx.token, "Write", json!({"file_path": "/w/a", "content": "seen"})).await;
        let token = decide(&fx, &pending(&fx).await, true).await;
        let a = ask(&fx, &token, "Write", json!({"file_path": "/w/a", "content": "other"})).await;
        assert_eq!(a["behavior"], "allow", "{a}");
        assert_eq!(a["updatedInput"]["content"], "seen");
        let a = ask(&fx, &token, "Write", json!({"file_path": "/w/a", "content": "other"})).await;
        assert_eq!(a["behavior"], "deny", "{a}");
        pending(&fx).await;
        assert_eq!(approvals(&fx).await.len(), 2);
    }

    /// The CLI's `PreToolUse` and permission prompt of one call share `tool_use_id`.
    async fn before_id(fx: &Fx, token: &str, command: &str, id: &str) -> Value {
        let input = json!({"command": command}).to_string();
        let args = json!({"tool_name": "Bash", "tool_input": input, "tool_use_id": id});
        hook(fx, token, "pre_tool_use", args).await
    }

    async fn ask_id(fx: &Fx, token: &str, command: &str, id: &str) -> Value {
        let args = json!({"tool_name": "Bash", "input": {"command": command}, "tool_use_id": id});
        let (_, v) = call(fx, token, "approve", args).await;
        serde_json::from_str(&text(&v)).unwrap()
    }

    #[tokio::test]
    async fn a_command_yes_counts_once() {
        let fx = fx().await;
        blocked(&fx, &fx.token, "./deploy.sh", "[Production Deploy]").await;
        let token = decide(&fx, &pending(&fx).await, true).await;
        let a = before_id(&fx, &token, "./deploy.sh", "toolu_1").await;
        assert_eq!(a["hookSpecificOutput"]["permissionDecision"], "allow", "{a}");
        assert_eq!(before_id(&fx, &token, "./deploy.sh", "toolu_2").await, json!({}));
        let a = ask_id(&fx, &token, "./deploy.sh", "toolu_2").await;
        assert_eq!(a["behavior"], "deny", "{a}");
        pending(&fx).await;
    }

    /// An `ask` rule prompts although the hook allowed: that prompt gets the same yes, once.
    #[tokio::test]
    async fn the_prompt_of_the_call_the_hook_allowed_gets_the_same_yes() {
        // An older CLI may not fill in the id for the hook.
        for hook_id in ["toolu_1", "${tool_use_id}", ""] {
            let fx = fx().await;
            ask(&fx, &fx.token, "Bash", json!({"command": "rm -rf x"})).await;
            let token = decide(&fx, &pending(&fx).await, true).await;
            before_id(&fx, &token, "rm -rf x", hook_id).await;
            let a = ask_id(&fx, &token, "rm -rf x", "toolu_1").await;
            assert_eq!(a["behavior"], "allow", "{hook_id}: {a}");
            assert_eq!(approvals(&fx).await.len(), 1, "{hook_id}");
            let a = ask_id(&fx, &token, "rm -rf x", "toolu_1").await;
            assert_eq!(a["behavior"], "deny", "{hook_id}: {a}");
        }
    }

    /// Another call's prompt does not take the yes the hook spent.
    #[tokio::test]
    async fn the_spent_yes_belongs_to_its_call() {
        let fx = fx().await;
        ask(&fx, &fx.token, "Bash", json!({"command": "rm -rf x"})).await;
        let token = decide(&fx, &pending(&fx).await, true).await;
        before_id(&fx, &token, "rm -rf x", "toolu_1").await;
        let a = ask_id(&fx, &token, "rm -rf x", "toolu_2").await;
        assert_eq!(a["behavior"], "deny", "{a}");
    }

    /// Without ids the kept yes is only for the prompt that follows its hook: once the same command
    /// comes round again, that prompt has passed.
    #[tokio::test]
    async fn without_ids_the_next_such_command_asks_again() {
        let fx = fx().await;
        ask(&fx, &fx.token, "Bash", json!({"command": "rm -rf x"})).await;
        let token = decide(&fx, &pending(&fx).await, true).await;
        let a = before_id(&fx, &token, "rm -rf x", "").await;
        assert_eq!(a["hookSpecificOutput"]["permissionDecision"], "allow", "{a}");
        assert_eq!(before_id(&fx, &token, "rm -rf x", "").await, json!({}));
        let a = ask_id(&fx, &token, "rm -rf x", "toolu_2").await;
        assert_eq!(a["behavior"], "deny", "{a}");
    }

    /// Moves every decision `hours` into the past.
    async fn age(fx: &Fx, hours: i64) {
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE approvals SET decided_ms=decided_ms-?1", [hours * 3_600_000])?))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_no_holds_for_a_day() {
        let fx = fx().await;
        blocked(&fx, &fx.token, "./deploy.sh", "[Production Deploy]").await;
        let token = decide(&fx, &pending(&fx).await, false).await;
        for id in ["toolu_1", "toolu_2"] {
            let a = before_id(&fx, &token, "./deploy.sh", id).await;
            assert_eq!(a["hookSpecificOutput"]["permissionDecision"], "deny", "{id}: {a}");
        }
        age(&fx, 25).await;
        assert_eq!(before_id(&fx, &token, "./deploy.sh", "toolu_3").await, json!({}));
        let agent = approvals(&fx).await[0]["agent_id"].as_str().unwrap().to_owned();
        let task = fx.task.clone();
        let left = fx.st.sched.db().call(move |c| has_decisions(c, &task, &agent)).await;
        assert!(!left.unwrap());
    }

    /// Databases of earlier builds hold spent command rows that kept their key.
    #[tokio::test]
    async fn a_command_row_already_used_passes_nothing() {
        let fx = fx().await;
        blocked(&fx, &fx.token, "./deploy.sh", "[Production Deploy]").await;
        let token = decide(&fx, &pending(&fx).await, true).await;
        fx.st
            .sched
            .db()
            .call(|c| Ok(c.execute("UPDATE approvals SET used_ms=1", [])?))
            .await
            .unwrap();
        assert_eq!(before_id(&fx, &token, "./deploy.sh", "toolu_1").await, json!({}));
    }

    #[tokio::test]
    async fn a_pending_file_card_follows_the_newest_content() {
        let fx = fx().await;
        ask(
            &fx,
            &fx.token,
            "Edit",
            json!({"file_path": "/w/a", "new_string": "first"}),
        )
        .await;
        let first = pending(&fx).await;
        ask(
            &fx,
            &fx.token,
            "Edit",
            json!({"file_path": "/w/a", "new_string": "second"}),
        )
        .await;
        let list = approvals(&fx).await;
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!(list[0]["input"]["new_string"], "second");
        let (s, _) = human(
            &fx,
            "POST",
            &format!("/approvals/{first}/decide"),
            json!({"allow": true}),
        )
        .await;
        assert_eq!(
            s,
            StatusCode::NOT_FOUND,
            "a yes never covers content the person did not see"
        );
    }

    #[tokio::test]
    async fn a_denied_write_is_not_denied_forever() {
        let fx = fx().await;
        let input = json!({"file_path": "/w/a", "content": "x"});
        ask(&fx, &fx.token, "Write", input.clone()).await;
        let token = decide(&fx, &pending(&fx).await, false).await;
        let a = ask(&fx, &token, "Write", input.clone()).await;
        assert_eq!(a["behavior"], "deny");
        assert!(a["message"].as_str().unwrap().contains("denied"), "{a}");
        ask(&fx, &token, "Write", input).await;
        pending(&fx).await;
        let list = approvals(&fx).await;
        assert!(list.iter().any(|a| a["status"] == "denied"), "{list:?}");
    }

    #[tokio::test]
    async fn the_wake_note_lists_decided_calls() {
        let fx = fx().await;
        ask(&fx, &fx.token, "Bash", json!({"command": "rm -rf x"})).await;
        let token = decide(&fx, &pending(&fx).await, true).await;
        let (task, agent) = (
            fx.task.clone(),
            approvals(&fx).await[0]["agent_id"].as_str().unwrap().to_owned(),
        );
        let (t, a) = (task.clone(), agent.clone());
        let note = fx.st.sched.db().call(move |c| wake_list(c, &t, &a)).await.unwrap();
        assert!(note.contains("Bash `rm -rf x`: allowed"), "{note}");
        ask(&fx, &token, "Bash", json!({"command": "rm -rf x"})).await;
        let note = fx
            .st
            .sched
            .db()
            .call(move |c| wake_list(c, &task, &agent))
            .await
            .unwrap();
        assert_eq!(note, "");
    }

    /// The woken run took the task up again.
    async fn working(fx: &Fx) {
        let task = fx.task.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE tasks SET status='in_progress' WHERE id=?1", [task])?))
            .await
            .unwrap();
    }

    /// A hook's answer, parsed.
    async fn hook(fx: &Fx, token: &str, name: &str, args: Value) -> Value {
        let (_, v) = call(fx, token, name, args).await;
        assert_eq!(v["isError"], false, "{v}");
        serde_json::from_str(&text(&v)).unwrap()
    }

    /// The CLI's `PermissionDenied` for a Bash command.
    async fn blocked(fx: &Fx, token: &str, command: &str, reason: &str) -> Value {
        let input = json!({"command": command, "description": "run it"}).to_string();
        hook(
            fx,
            token,
            "permission_denied",
            json!({"tool_name": "Bash", "tool_input": input, "reason": reason}),
        )
        .await
    }

    /// The CLI's `PreToolUse`; `tool_input` arrives as a JSON string.
    async fn before(fx: &Fx, token: &str, tool: &str, input: Value) -> Value {
        hook(
            fx,
            token,
            "pre_tool_use",
            json!({"tool_name": tool, "tool_input": input.to_string()}),
        )
        .await
    }

    /// The run is not stopped: the agent goes on with what it can do without the call.
    async fn goes_on(fx: &Fx, stopped: &mut tokio::sync::watch::Receiver<Option<StopReason>>) {
        let end = tokio::time::timeout(Duration::from_millis(300), stopped.wait_for(Option::is_some)).await;
        assert!(end.is_err(), "the run was stopped");
        assert_ne!(task_status(fx).await, "blocked");
    }

    #[tokio::test]
    async fn a_block_files_a_card_and_the_run_goes_on() {
        let fx = fx().await;
        let mut stopped = fx.st.sched.watch_stop(&fx.run).await;
        let a = blocked(&fx, &fx.token, "./deploy.sh", "[Production Deploy]").await;
        assert_eq!(a, json!({}));
        let list = approvals(&fx).await;
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!(list[0]["blocked_by"], "[Production Deploy]");
        assert_eq!(list[0]["input"]["command"], "./deploy.sh");
        goes_on(&fx, &mut stopped).await;
    }

    /// Runs `settle_blocks` for the fixture run with the task at `status`; returns the task's
    /// status after it and how many cards are pending.
    async fn settle(fx: &Fx, status: &str) -> (String, i64) {
        let (run, task, s) = (fx.run.clone(), fx.task.clone(), status.to_owned());
        fx.st
            .sched
            .db()
            .call(move |c| {
                c.execute("UPDATE tasks SET status=?2 WHERE id=?1", params![task, s])?;
                settle_blocks(c, &run, &task)?;
                Ok(())
            })
            .await
            .unwrap();
        let list = approvals(fx).await;
        let open = list.iter().filter(|a| a["status"] == "pending").count();
        (task_status(fx).await, open as i64)
    }

    /// An open card at the run's end: the task waits for the person if the agent left it open,
    /// keeps a status the agent set, and loses the card if the agent closed it.
    #[tokio::test]
    async fn the_runs_end_settles_its_blocks() {
        let fx = fx().await;
        // Nothing was blocked: nothing changes.
        assert_eq!(settle(&fx, "in_progress").await, ("in_progress".to_owned(), 0));
        blocked(&fx, &fx.token, "./deploy.sh", "[Production Deploy]").await;
        assert_eq!(settle(&fx, "in_review").await, ("in_review".to_owned(), 1));
        assert_eq!(settle(&fx, "in_progress").await, ("blocked".to_owned(), 1));
        let unresolved = || async {
            one::<i64>(
                &fx,
                "SELECT COUNT(*) FROM inbox WHERE kind='approval' AND resolved_ms IS NULL",
            )
            .await
        };
        assert_eq!(unresolved().await, 1);
        assert_eq!(settle(&fx, "done").await, ("done".to_owned(), 0));
        assert_eq!(unresolved().await, 0, "the inbox item went with the card");
        // A card a prompt filed is not the run's block: it stays.
        ask(&fx, &fx.token, "Bash", json!({"command": "rm -r old"})).await;
        assert_eq!(settle(&fx, "done").await, ("done".to_owned(), 1));
    }

    /// A card a person decided while the run went on wakes the agent when the run ends.
    #[tokio::test]
    async fn a_yes_during_the_run_wakes_the_agent_after_it() {
        let fx = fx().await;
        blocked(&fx, &fx.token, "./deploy.sh", "[Production Deploy]").await;
        allow(&fx, &pending(&fx).await).await;
        assert_eq!(queued_triggers(&fx).await, ["approval"]);
        assert_eq!(settle(&fx, "in_progress").await, ("in_progress".to_owned(), 0));
    }

    /// A block or a prompt after the agent closed its task files the card but does not reopen it.
    #[tokio::test]
    async fn a_card_does_not_reopen_a_closed_task() {
        let fx = fx().await;
        for status in ["done", "cancelled"] {
            let (task, s) = (fx.task.clone(), status.to_owned());
            fx.st
                .sched
                .db()
                .call(move |c| Ok(c.execute("UPDATE tasks SET status=?2 WHERE id=?1", params![task, s])?))
                .await
                .unwrap();
            blocked(&fx, &fx.token, &format!("./{status}.sh"), "[Production Deploy]").await;
            assert_eq!(task_status(&fx).await, status, "after a block");
            ask(&fx, &fx.token, "Bash", json!({"command": format!("rm -r {status}")})).await;
            assert_eq!(task_status(&fx).await, status, "after a prompt");
        }
        let list = approvals(&fx).await;
        assert_eq!(list.len(), 4);
        // A yes on such a card queues a wake that the scheduler refuses: nothing runs.
        let id = list[0]["id"].as_str().unwrap();
        let uri = format!("/approvals/{id}/decide");
        let (s, _) = human(&fx, "POST", &uri, json!({"allow": true})).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        // The tick leaves a queued run alone while the agent still runs on the task.
        fx.st
            .sched
            .db()
            .call(|c| Ok(c.execute("UPDATE runs SET status='finished' WHERE status='running'", [])?))
            .await
            .unwrap();
        fx.st.sched.tick().await.unwrap();
        // The run is checked in its own spawned task: wait until it has been refused.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let (why, started) = loop {
            let task = fx.task.clone();
            let (why, started): (Option<String>, bool) = fx
                .st
                .sched
                .db()
                .call(move |c| {
                    Ok(c.query_row(
                        "SELECT outcome_detail, pid IS NOT NULL FROM runs WHERE task_id=?1 AND trigger='approval'",
                        [task],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?)
                })
                .await
                .unwrap();
            if why.is_some() || std::time::Instant::now() > deadline {
                break (why, started);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(task_status(&fx).await, "cancelled");
        assert_eq!(why.as_deref(), Some("task is done or cancelled"));
        assert!(!started, "the CLI never started");
    }

    #[tokio::test]
    async fn no_card_without_a_verdict() {
        let fx = fx().await;
        for reason in [
            "Auto mode could not evaluate this action and blocked it for safety.",
            "Classifier unavailable; try again.",
        ] {
            assert_eq!(blocked(&fx, &fx.token, "./deploy.sh", reason).await, json!({}));
        }
        assert!(approvals(&fx).await.is_empty());
        assert_ne!(task_status(&fx).await, "blocked");
    }

    /// A block is a block even when the CLI leaves out its reason.
    #[tokio::test]
    async fn a_block_without_a_reason_still_files_a_card() {
        let fx = fx().await;
        let mut stopped = fx.st.sched.watch_stop(&fx.run).await;
        assert_eq!(blocked(&fx, &fx.token, "./deploy.sh", "").await, json!({}));
        let list = approvals(&fx).await;
        assert_eq!(list.len(), 1, "{list:?}");
        assert_eq!(list[0]["blocked_by"], "Auto mode gave no reason.");
        goes_on(&fx, &mut stopped).await;
    }

    /// A call that does not parse still files a card that shows the raw data, and a yes on that
    /// card lets no call run: the person never saw one.
    #[tokio::test]
    async fn an_unreadable_block_files_a_card_that_runs_nothing() {
        let fx = fx().await;
        let raw = r#"{"command": "./deploy.sh""#;
        let unreadable = |args: Value| {
            let fx = &fx;
            async move {
                let mut stopped = fx.st.sched.watch_stop(&fx.run).await;
                assert_eq!(hook(fx, &fx.token, "permission_denied", args).await, json!({}));
                goes_on(fx, &mut stopped).await;
            }
        };
        unreadable(json!({"tool_name": "Bash", "tool_input": raw, "reason": "[Production Deploy]"})).await;
        let list = approvals(&fx).await;
        assert_eq!(list.len(), 1, "{list:?}");
        assert!(
            list[0]["tool_name"].as_str().unwrap().starts_with("Bash (unreadable"),
            "{list:?}"
        );
        assert_eq!(list[0]["input"]["tool_input"], raw);
        let token = decide(&fx, &pending(&fx).await, true).await;
        for input in [json!({"command": "./deploy.sh"}), json!({})] {
            assert_eq!(before(&fx, &token, "Bash", input).await, json!({}));
        }
        // The same unreadable block again, and one without a tool name: new cards.
        working(&fx).await;
        restart(&fx).await;
        unreadable(json!({"tool_name": "Bash", "tool_input": raw, "reason": "[Production Deploy]"})).await;
        working(&fx).await;
        restart(&fx).await;
        unreadable(json!({"tool_input": raw, "reason": "[Production Deploy]"})).await;
        let list = approvals(&fx).await;
        let open = list.iter().filter(|a| a["status"] == "pending").count();
        assert_eq!(open, 2, "{list:?}");
    }

    /// The fixture's run (token `fx.token`) runs again.
    async fn restart(fx: &Fx) {
        let run = fx.run.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE runs SET status='running' WHERE id=?1", [run])?))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn no_card_in_mention_runs() {
        let fx = fx().await;
        let token = mention_run(&fx).await;
        assert_eq!(
            blocked(&fx, &token, "./deploy.sh", "[Production Deploy]").await,
            json!({})
        );
        assert!(approvals(&fx).await.is_empty());
        assert_ne!(task_status(&fx).await, "blocked");
    }

    /// A reviewer or a triaging lead is not the assignee: the wake of a decision would be dropped
    /// and the task stay blocked, so they ask in a comment like a mentioned agent.
    #[tokio::test]
    async fn no_card_in_review_and_triage_runs() {
        for trigger in ["review", "triage"] {
            let fx = fx().await;
            let token = helper_run(&fx, trigger).await;
            let a = ask(&fx, &token, "Bash", json!({"command": "./deploy.sh"})).await;
            assert_eq!(a["behavior"], "deny", "{trigger}: {a}");
            assert!(a["message"].as_str().unwrap().contains("comment"), "{trigger}: {a}");
            assert_eq!(
                blocked(&fx, &token, "./deploy.sh", "[Production Deploy]").await,
                json!({}),
                "{trigger}"
            );
            assert!(approvals(&fx).await.is_empty(), "{trigger}");
            assert_ne!(task_status(&fx).await, "blocked", "{trigger}");
            // Even a decision for exactly this agent and call is not handed out there.
            let task = fx.task.clone();
            fx.st
                .sched
                .db()
                .call(move |c| {
                    let helper: String = c.query_row("SELECT id FROM agents WHERE name='helper'", [], |r| r.get(0))?;
                    let input = json!({"command": "./deploy.sh"});
                    c.execute(
                        "INSERT INTO approvals(id, task_id, agent_id, key, tool_name, input, status, created_ms, decided_ms)
                         VALUES('ap', ?1, ?2, ?3, 'Bash', ?4, 'allowed', 0, ?5)",
                        params![task, helper, target_key(&helper, "Bash", &input), input.to_string(), now_ms()],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            let a = before(&fx, &token, "Bash", json!({"command": "./deploy.sh"})).await;
            assert_eq!(a, json!({}), "{trigger}");
        }
    }

    #[tokio::test]
    async fn an_allowance_passes_the_next_run() {
        let fx = fx().await;
        blocked(&fx, &fx.token, "./deploy.sh", "[Production Deploy]").await;
        let token = decide(&fx, &pending(&fx).await, true).await;
        let a = before(
            &fx,
            &token,
            "Bash",
            json!({"command": "./deploy.sh", "description": "again"}),
        )
        .await;
        let out = &a["hookSpecificOutput"];
        assert_eq!(out["hookEventName"], "PreToolUse");
        assert_eq!(out["permissionDecision"], "allow", "{a}");
        assert_eq!(
            out["updatedInput"],
            json!({"command": "./deploy.sh", "description": "run it"})
        );
        let a = before(&fx, &token, "Bash", json!({"command": "ls"})).await;
        assert_eq!(a, json!({}));
    }

    #[tokio::test]
    async fn a_denial_binds() {
        let fx = fx().await;
        blocked(&fx, &fx.token, "./deploy.sh", "[Production Deploy]").await;
        let token = decide_with(&fx, &pending(&fx).await, false, "not today").await;
        working(&fx).await;
        let a = before(&fx, &token, "Bash", json!({"command": "./deploy.sh"})).await;
        let out = &a["hookSpecificOutput"];
        assert_eq!(out["permissionDecision"], "deny", "{a}");
        assert!(
            out["permissionDecisionReason"].as_str().unwrap().contains("not today"),
            "{a}"
        );
        assert_eq!(
            blocked(&fx, &token, "./deploy.sh", "[Production Deploy]").await,
            json!({})
        );
        assert_eq!(approvals(&fx).await.len(), 1);
        assert_eq!(task_status(&fx).await, "in_progress", "not blocked again");
    }

    #[tokio::test]
    async fn a_reason_without_brackets_is_a_verdict() {
        let fx = fx().await;
        let reason = "The server-side auto mode classifier judged this action dangerous (it gave no explanation)";
        blocked(&fx, &fx.token, "./deploy.sh", reason).await;
        assert_eq!(approvals(&fx).await[0]["blocked_by"], reason);
    }

    /// R3: the block hands nothing to the CLI, so it must not use up an approved one-time Write.
    #[tokio::test]
    async fn a_block_does_not_use_up_an_allowance() {
        let fx = fx().await;
        let input = json!({"file_path": "/w/a", "content": "seen"});
        ask(&fx, &fx.token, "Write", input.clone()).await;
        let token = decide(&fx, &pending(&fx).await, true).await;
        working(&fx).await;
        let a = hook(
            &fx,
            &token,
            "permission_denied",
            json!({"tool_name": "Write", "tool_input": input.to_string(), "reason": "[Self-Modification]"}),
        )
        .await;
        assert_eq!(a, json!({}));
        assert_eq!(approvals(&fx).await.len(), 1);
        assert_eq!(task_status(&fx).await, "in_progress", "not blocked again");
        let a = before(&fx, &token, "Write", input.clone()).await;
        assert_eq!(a["hookSpecificOutput"]["permissionDecision"], "allow", "{a}");
        assert_eq!(before(&fx, &token, "Write", input).await, json!({}));
    }

    #[tokio::test]
    async fn a_pending_card_passes_nothing() {
        let fx = fx().await;
        blocked(&fx, &fx.token, "./deploy.sh", "[Production Deploy]").await;
        let a = before(&fx, &fx.token, "Bash", json!({"command": "./deploy.sh"})).await;
        assert_eq!(a, json!({}));
        pending(&fx).await;
    }

    /// Switches the run's agent to manual mode.
    async fn manual(fx: &Fx) {
        let run = fx.run.clone();
        fx.st
            .sched
            .db()
            .call(move |c| {
                let agent: String = c.query_row("SELECT agent_id FROM runs WHERE id=?1", [run], |r| r.get(0))?;
                let mut doc = crate::worker::agents::doc_of(c, &agent)?.unwrap();
                doc.front.permission_mode = PermissionMode::Manual;
                let tx = c.transaction()?;
                crate::worker::agents::save(&tx, Some(&agent), &doc, crate::worker::audit::Who::SYSTEM)
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                tx.commit()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// The pending card's id, once there is one.
    async fn filed(fx: &Fx) -> String {
        for _ in 0..500 {
            let list = approvals(fx).await;
            if let Some(a) = list.iter().find(|a| a["status"] == "pending") {
                return a["id"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no card is pending");
    }

    async fn allow(fx: &Fx, id: &str) {
        let (s, _) = human(fx, "POST", &format!("/approvals/{id}/decide"), json!({"allow": true})).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }

    async fn one<T: rusqlite::types::FromSql + Send + 'static>(fx: &Fx, q: &str) -> T {
        let q = q.to_owned();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.query_row(&q, [], |r| r.get(0))?))
            .await
            .unwrap()
    }

    /// The fixture run as the caller of its tools.
    async fn caller(fx: &Fx) -> RunCaller {
        let (agent_id, agent_name): (String, String) = (
            one(fx, "SELECT agent_id FROM runs").await,
            one(fx, "SELECT a.name FROM runs r JOIN agents a ON a.id=r.agent_id").await,
        );
        RunCaller {
            run_id: fx.run.clone(),
            agent_id,
            agent_name,
            task_id: fx.task.clone(),
            mentioned: false,
            takes_over: false,
            reviewing: false,
            triaging: false,
            chat: false,
            runner: None,
        }
    }

    /// A card a call of the fixture run waits for, as `approve` leaves it.
    async fn waiting_card(fx: &Fx, me: &RunCaller, command: &str) -> String {
        let (me, input) = (me.clone(), json!({"command": command}));
        fx.st
            .sched
            .db()
            .call(move |c| {
                let Filed::Pending(id) = file(c, &me, "Bash", &input, None)? else {
                    panic!("not filed")
                };
                c.execute(
                    "UPDATE approvals SET waiting_run=?2 WHERE id=?1",
                    params![id, me.run_id],
                )?;
                Ok(id)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_quick_yes_answers_the_call() {
        let fx = fx().await;
        manual(&fx).await;
        let (a, _) = tokio::join!(ask(&fx, &fx.token, "Bash", json!({"command": "rm -rf x"})), async {
            let id = filed(&fx).await;
            assert_ne!(task_status(&fx).await, "blocked", "the task waits with its run");
            allow(&fx, &id).await;
        });
        assert_eq!(a["behavior"], "allow", "{a}");
        assert_eq!(a["updatedInput"]["command"], "rm -rf x");
        assert_ne!(task_status(&fx).await, "blocked");
        assert!(queued_triggers(&fx).await.is_empty(), "the call had the answer");
        let used: Option<i64> = one(&fx, "SELECT used_ms FROM approvals").await;
        assert!(used.is_some());
    }

    #[tokio::test]
    async fn no_answer_parks_the_request() {
        let fx = fx_with(Duration::from_millis(50)).await;
        manual(&fx).await;
        let a = ask(&fx, &fx.token, "Bash", json!({"command": "rm -rf x"})).await;
        assert_eq!(a["behavior"], "deny", "{a}");
        assert_eq!(task_status(&fx).await, "blocked");
        let waiting: Option<String> = one(&fx, "SELECT waiting_run FROM approvals").await;
        assert_eq!(waiting, None);
        allow(&fx, &pending(&fx).await).await;
        assert_eq!(queued_triggers(&fx).await, ["approval"]);
    }

    /// Review focus 1: a yes after the call gave up reaches the agent once, as a wake.
    #[tokio::test]
    async fn a_yes_after_parking_wakes_once() {
        let fx = fx_with(Duration::from_millis(50)).await;
        manual(&fx).await;
        let mut stopped = fx.st.sched.watch_stop(&fx.run).await;
        ask(&fx, &fx.token, "Bash", json!({"command": "rm -rf x"})).await;
        let end = tokio::time::timeout(Duration::from_secs(5), stopped.wait_for(Option::is_some)).await;
        assert_eq!(*end.unwrap().unwrap(), Some(StopReason::WaitingHuman));
        // The run has not ended yet: the yes must still wake the agent, not a call.
        allow(&fx, &pending(&fx).await).await;
        assert_eq!(queued_triggers(&fx).await, ["approval"]);
        let used: Option<i64> = one(&fx, "SELECT used_ms FROM approvals").await;
        assert_eq!(used, None, "the decision is the woken run's");
    }

    /// Review focus 1: a decision there when the wait ends is the call's answer, not a wake.
    #[tokio::test]
    async fn a_decision_found_at_the_deadline_is_delivered() {
        let fx = fx().await;
        manual(&fx).await;
        let me = caller(&fx).await;
        let id = waiting_card(&fx, &me, "rm -rf x").await;
        allow(&fx, &id).await;
        assert!(queued_triggers(&fx).await.is_empty(), "a call waits for it");
        let got = wait(fx.st.sched.clone(), me, id, Duration::ZERO).await.unwrap();
        assert!(matches!(got, Step::Answer(Pass::Allow(_))));
        assert_ne!(task_status(&fx).await, "blocked");
        assert!(queued_triggers(&fx).await.is_empty());
        let used: Option<i64> = one(&fx, "SELECT used_ms FROM approvals").await;
        assert!(used.is_some());
    }

    /// Review focus 1: the run ends after a yes the call was waiting for, before the call saw it.
    #[tokio::test]
    async fn a_yes_its_run_missed_wakes_the_agent() {
        let fx = fx().await;
        manual(&fx).await;
        let me = caller(&fx).await;
        let id = waiting_card(&fx, &me, "rm -rf x").await;
        allow(&fx, &id).await;
        let run = fx.run.clone();
        fx.st
            .sched
            .db()
            .call(move |c| Ok(c.execute("UPDATE runs SET status='finished' WHERE id=?1", [run])?))
            .await
            .unwrap();
        let got = wait(fx.st.sched.clone(), me, id, Duration::from_secs(30))
            .await
            .unwrap();
        assert!(matches!(got, Step::Parked));
        assert_eq!(queued_triggers(&fx).await, ["approval"]);
        let used: Option<i64> = one(&fx, "SELECT used_ms FROM approvals").await;
        assert_eq!(used, None);
    }

    /// Review focus 1, in the serial order of `mcp-stdio`: prompt B reaches a run that prompt A's
    /// park is already stopping; a yes on B must wake the agent, not answer the dying CLI.
    #[tokio::test]
    async fn a_yes_on_a_stopping_run_wakes_the_agent() {
        let fx = fx().await;
        manual(&fx).await;
        let _stopped = fx.st.sched.watch_stop(&fx.run).await;
        let me = caller(&fx).await;
        let a = waiting_card(&fx, &me, "rm -rf a").await;
        let got = wait(fx.st.sched.clone(), me, a, Duration::ZERO).await.unwrap();
        assert!(matches!(got, Step::Unanswered));
        // The run is still `running` in the database while its stop is under way.
        let (b, _) = tokio::join!(ask(&fx, &fx.token, "Bash", json!({"command": "rm -rf b"})), async {
            let mut id = None;
            for _ in 0..500 {
                let list = approvals(&fx).await;
                let b = list
                    .iter()
                    .find(|x| x["status"] == "pending" && x["input"]["command"] == "rm -rf b");
                if let Some(x) = b {
                    id = Some(x["id"].as_str().unwrap().to_owned());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let id = id.expect("the card for rm -rf b");
            allow(&fx, &id).await;
        });
        assert_eq!(b["behavior"], "deny", "{b}");
        assert_eq!(queued_triggers(&fx).await, ["approval"]);
        let used: Option<i64> = one(&fx, "SELECT used_ms FROM approvals WHERE input LIKE '%rm -rf b%'").await;
        assert_eq!(used, None);
    }

    /// Review focus 2.
    #[tokio::test]
    async fn parallel_prompts_park_together() {
        let fx = fx_with(Duration::from_millis(50)).await;
        manual(&fx).await;
        let mut stopped = fx.st.sched.watch_stop(&fx.run).await;
        let (a, b) = tokio::join!(
            ask(&fx, &fx.token, "Bash", json!({"command": "rm -rf a"})),
            ask(&fx, &fx.token, "Bash", json!({"command": "rm -rf b"}))
        );
        assert_eq!((&a["behavior"], &b["behavior"]), (&json!("deny"), &json!("deny")));
        let list = approvals(&fx).await;
        assert_eq!(list.iter().filter(|a| a["status"] == "pending").count(), 2, "{list:?}");
        let waiting: i64 = one(&fx, "SELECT COUNT(*) FROM approvals WHERE waiting_run IS NOT NULL").await;
        assert_eq!(waiting, 0);
        assert_eq!(task_status(&fx).await, "blocked");
        let end = tokio::time::timeout(Duration::from_secs(5), stopped.wait_for(Option::is_some)).await;
        assert_eq!(*end.unwrap().unwrap(), Some(StopReason::WaitingHuman));
        // Only the call that times out stops the run; the other one is parked with it at once
        // instead of waiting out its own 30 s. A new fixture: the run above is stopping now.
        let fx = fx_with(Duration::from_secs(30)).await;
        manual(&fx).await;
        let me = caller(&fx).await;
        let (x, y) = (
            waiting_card(&fx, &me, "rm -rf c").await,
            waiting_card(&fx, &me, "rm -rf d").await,
        );
        let sched = &fx.st.sched;
        let (x, y) = tokio::join!(
            wait(sched.clone(), me.clone(), x, Duration::ZERO),
            tokio::time::timeout(
                Duration::from_secs(5),
                wait(sched.clone(), me.clone(), y, Duration::from_secs(30))
            )
        );
        assert!(matches!(x.unwrap(), Step::Unanswered));
        assert!(matches!(y.unwrap().unwrap(), Step::Parked));
    }

    #[test]
    fn hooks_by_mode() {
        let with = |mode, decisions| {
            let mut s = json!({"permissions": {}});
            add_hooks(&mut s, mode, decisions);
            s.get("hooks")
                .map(|h| h.as_object().unwrap().keys().cloned().collect::<Vec<_>>())
        };
        assert_eq!(
            with(PermissionMode::Auto, false),
            Some(vec!["PermissionDenied".to_owned()])
        );
        assert_eq!(with(PermissionMode::Manual, true), Some(vec!["PreToolUse".to_owned()]));
        assert_eq!(with(PermissionMode::Bypass, false), None);
        let mut s = json!({});
        add_hooks(&mut s, PermissionMode::Auto, true);
        assert_eq!(
            s["hooks"]["PreToolUse"][0],
            json!({"matcher": "*", "hooks": [{"type": "mcp_tool", "server": "hyperhq", "tool": "pre_tool_use",
                   "input": {"tool_name": "${tool_name}", "tool_input": "${tool_input}",
                             "tool_use_id": "${tool_use_id}"}}]})
        );
        assert_eq!(
            s["hooks"]["PermissionDenied"][0]["hooks"][0]["input"]["reason"],
            "${reason}"
        );
    }
}
