//! Permission prompts of the claude CLI: a person decides a tool call on a card; the decision
//! matches later calls by their target and hands back the input the person saw.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::api::{ApiResult, WorkerState, db};
use super::mcp::{RunCaller, ask_human, cli_choices};
use super::store;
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

/// The row this call matches, without marking it used. An expired allowance loses its key and
/// counts as absent; the row stays for the timeline and `GET /approvals`.
fn find(c: &Connection, caller: &RunCaller, tool: &str, input: &Value) -> anyhow::Result<Option<Row>> {
    let key = target_key(&caller.agent_id, tool, input);
    let row = c
        .query_row(
            "SELECT id, status, reason, COALESCE(decided_ms, 0), input FROM approvals
             WHERE task_id=?1 AND key=?2 AND id NOT IN (SELECT id FROM sudo_commands)",
            params![caller.task_id, key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((id, status, reason, decided, stored)) = row else {
        return Ok(None);
    };
    if status == "allowed" && now_ms() - decided > APPROVAL_TTL_MS {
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

/// Hands a decided row's decision out: marks it used, and a single-use row then counts as absent.
fn deliver(c: &Connection, row: Row, tool: &str) -> anyhow::Result<Pass> {
    c.execute(
        "UPDATE approvals SET used_ms=COALESCE(used_ms, ?2) WHERE id=?1",
        params![row.id, now_ms()],
    )?;
    if single_use(tool) {
        free_key(c, &row.id)?;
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
            let pass = deliver(&tx, row, tool)?;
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
pub fn take(c: &mut Connection, caller: &RunCaller, tool: &str, input: &Value) -> anyhow::Result<Option<Pass>> {
    let tx = c.transaction()?;
    let pass = match find(&tx, caller, tool, input)? {
        Some(row) if row.status != "pending" => Some(deliver(&tx, row, tool)?),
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
    if caller.mentioned {
        return deny("You were only mentioned on this task; ask its assignee or a person in a comment instead.");
    }
    let c2 = caller.clone();
    let filed = db(st, move |c| {
        let filed = file(c, &c2, &tool, &input, None)?;
        if matches!(filed, Filed::Pending(_)) {
            // New, or hit again while waiting (e.g. after a wake): the task waits for a person.
            store::set_task_status(c, c2.actor().who(), &c2.task_id, "blocked")?;
        }
        Ok(filed)
    })
    .await?;
    match filed {
        Filed::Allowed(stored) => Ok(json!(json!({"behavior": "allow", "updatedInput": stored}).to_string())),
        Filed::Denied(reason) => deny(format!("A person denied this. {}", reason.unwrap_or_default()).trim()),
        Filed::Pending(_) => {
            st.sched.stop_run_soon(caller.run_id.clone(), StopReason::WaitingHuman);
            deny(
                "This needs a person's approval. It is in their inbox; stop now, this run ends and you will be woken with the decision.",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::mcp::tests::{Fx, call, fx_with, human, text};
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

    /// Finishes the run, decides `id` and starts the woken run; returns its token.
    async fn decide(fx: &Fx, id: &str, allow: bool) -> String {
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
            json!({"allow": allow, "reason": "no"}),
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
}
