//! Commands an agent on a remote runner asks to run as root (mac remote runner design
//! 2026-11-20, slice S5). A person allows one, the root helper in the VM fetches it and runs it
//! once, and the agent's `request_sudo` call returns its output.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::api::{ApiError, ApiResult, WorkerState, db};
use super::audit;
use super::mcp::RunCaller;
use super::scheduler::Scheduler;
use super::{runners, store};
use crate::db::{new_id, now_ms};
use crate::run::outcome::StopReason;

/// How long a call waits for a person and the command. Our own `mcp-stdio --url` gives up after
/// 300 s, so it must answer before that.
pub const WAIT: Duration = Duration::from_secs(240);
/// A yes nobody used and a result nobody fetched count for a day.
const TTL_MS: i64 = 24 * 3_600_000;
const COMMAND_MAX: usize = 1000;
const REASON_MAX: usize = 300;
/// Telegram offers buttons only for a command up to this long: its message shows all of it.
const BUTTONS_MAX: usize = 300;

/// Whether a person reading a text does not see this character, or sees the text in another order.
fn hidden(ch: char) -> bool {
    ch.is_control()
        || matches!(ch,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}'
            | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
}

/// Checks what a person will read, and picks the user the whole line runs as: `admin` for
/// Homebrew, which refuses root, else `root`. A mistake here never adds rights.
pub fn check(command: &str, reason: &str) -> Result<&'static str, String> {
    if command.trim().is_empty() || command.len() > COMMAND_MAX || !command.bytes().all(|b| (b' '..=b'~').contains(&b))
    {
        return Err(format!(
            "`command` must be one line of plain ASCII, at most {COMMAND_MAX} characters. \
             Put anything longer into a script in your task folder and run that."
        ));
    }
    if reason.trim().is_empty() || reason.chars().count() > REASON_MAX || reason.chars().any(hidden) {
        return Err(format!(
            "`reason` must be one line without hidden characters, at most {REASON_MAX} characters."
        ));
    }
    Ok(match command.split(' ').find(|w| !w.is_empty()) {
        Some("brew" | "/opt/homebrew/bin/brew") => "admin",
        _ => "root",
    })
}

/// The request this call is about: the agent's open one for the same command on this task and
/// runner (or its result nobody fetched yet), else a new one a person is asked about.
fn find_or_create(
    c: &mut Connection,
    caller: &RunCaller,
    runner: &str,
    command: &str,
    reason: &str,
    run_as: &str,
) -> ApiResult<String> {
    let now = now_ms();
    let tx = c.transaction()?;
    // Old yeses and results end here: the same call then starts over.
    let stale: Vec<String> = tx
        .prepare(
            "SELECT s.id FROM sudo_commands s JOIN approvals a ON a.id=s.id
             WHERE a.task_id=?1 AND s.delivered_ms IS NULL AND (
               (s.state='done' AND s.finished_ms<?2)
               OR (s.state IN ('asked', 'parked', 'ready') AND a.status='allowed' AND a.decided_ms<?2))",
        )?
        .query_map(params![caller.task_id, now - TTL_MS], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in stale {
        close(&tx, &id, "Nobody used this within a day.", now)?;
        tx.execute("UPDATE sudo_commands SET delivered_ms=?2 WHERE id=?1", params![id, now])?;
    }
    let found: Option<(String, String)> = tx
        .query_row(
            "SELECT s.id, s.state FROM sudo_commands s JOIN approvals a ON a.id=s.id
             WHERE a.task_id=?1 AND a.agent_id=?2 AND s.runner=?3 AND s.command=?4 AND s.delivered_ms IS NULL
             ORDER BY s.created_ms LIMIT 1",
            params![caller.task_id, caller.agent_id, runner, command],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    // A result can be fetched without the helper; anything else needs it to run.
    if !matches!(&found, Some((_, state)) if state == "running" || state == "done")
        && !runners::root_online(&tx, runner, now)?
    {
        return Err(ApiError::Conflict(format!(
            "The root helper on {runner} is not running, so nothing can run as root now and nobody was asked. \
             Say so in your report if you need it."
        )));
    }
    if let Some((id, _)) = found {
        // `running` keeps its run: otherwise this call would undo the cancel of an ended run's
        // command. `ready` is made ready again by the wait, with this run's folder.
        let mine = tx.execute(
            "UPDATE sudo_commands SET run_id=?2, state='asked' WHERE id=?1 AND state IN ('asked', 'parked', 'ready')",
            params![id, caller.run_id],
        )?;
        if mine > 0 {
            tx.execute(
                "UPDATE inbox SET run_id=?2 WHERE task_id=?1 AND kind='sudo' AND resolved_ms IS NULL",
                params![caller.task_id, caller.run_id],
            )?;
        }
        tx.commit()?;
        return Ok(id);
    }
    let id = new_id();
    let input = json!({"command": command, "reason": reason, "run_as": run_as, "runner": runner});
    // Its own id as the key: the unique index must never join two requests.
    tx.execute(
        "INSERT INTO approvals(id, task_id, agent_id, run_id, key, tool_name, input, status, created_ms)
         VALUES(?1, ?2, ?3, ?4, ?1, 'request_sudo', ?5, 'pending', ?6)",
        params![
            id,
            caller.task_id,
            caller.agent_id,
            caller.run_id,
            input.to_string(),
            now
        ],
    )?;
    tx.execute(
        "INSERT INTO sudo_commands(id, runner, run_id, command, reason, run_as, state, created_ms)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'asked', ?7)",
        params![id, runner, caller.run_id, command, reason, run_as, now],
    )?;
    store::upsert_inbox_ref(
        &tx,
        "sudo",
        Some(&caller.task_id),
        Some(&caller.run_id),
        (command.len() <= BUTTONS_MAX).then_some(id.as_str()),
        &format!(
            "{} wants to run as {run_as} on {runner}: {command}\nReason: {reason}",
            caller.agent_name
        ),
    )?;
    let mut detail = input;
    detail["task"] = json!(caller.task_id);
    audit::record(&tx, caller.actor().who(), "sudo.request", &id, &detail)?;
    tx.commit()?;
    Ok(id)
}

/// Where a waiting call stands.
#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    /// There is a result (or a refusal) to return.
    Done,
    /// The asking run is no longer running.
    Ended,
    /// Nobody decided in time.
    Unanswered,
    /// Allowed, but the helper did not fetch it in time.
    Unfetched,
    /// Started, but not finished in time.
    StillRunning,
}

/// Moves a request on as far as it goes now. `workdir`: the run's folder in the VM, while the run
/// is live there. `late`: the call has waited long enough.
fn step(c: &mut Connection, caller: &RunCaller, id: &str, workdir: Option<&str>, late: bool) -> anyhow::Result<Step> {
    let tx = c.transaction()?;
    let (state, run_id, status): (String, String, String) = tx.query_row(
        "SELECT s.state, s.run_id, a.status FROM sudo_commands s JOIN approvals a ON a.id=s.id WHERE s.id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let alive: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE id=?1 AND status='running')",
        [&caller.run_id],
        |r| r.get(0),
    )?;
    let Some(workdir) = workdir.filter(|_| alive) else {
        if run_id == caller.run_id {
            park(&tx, caller, id, &status)?;
        }
        tx.commit()?;
        return Ok(Step::Ended);
    };
    let out = match (state.as_str(), status.as_str()) {
        ("done", _) => Step::Done,
        ("running", _) if late => Step::StillRunning,
        (_, "pending") if late => {
            park(&tx, caller, id, &status)?;
            Step::Unanswered
        }
        (_, "allowed") if late => {
            park(&tx, caller, id, &status)?;
            Step::Unfetched
        }
        (_, "allowed") => {
            tx.execute(
                "UPDATE sudo_commands SET state='ready', run_id=?2, workdir=?3
                 WHERE id=?1 AND state IN ('asked', 'parked')",
                params![id, caller.run_id, workdir],
            )?;
            Step::Wait
        }
        _ => Step::Wait,
    };
    tx.commit()?;
    Ok(out)
}

/// Nobody waits for this request any more: it cannot start, and if a person has not decided yet,
/// its task is blocked until they do (their decision then wakes the agent).
fn park(c: &Connection, caller: &RunCaller, id: &str, status: &str) -> anyhow::Result<()> {
    let parked = c.execute(
        "UPDATE sudo_commands SET state='parked' WHERE id=?1 AND state IN ('asked', 'ready')",
        [id],
    )?;
    if parked > 0 && status == "pending" {
        let closed: bool = c.query_row(
            "SELECT status IN ('done', 'cancelled') FROM tasks WHERE id=?1",
            [&caller.task_id],
            |r| r.get(0),
        )?;
        if !closed {
            store::set_task_status(c, caller.actor().who(), &caller.task_id, "blocked")?;
        }
    }
    Ok(())
}

/// Waits until there is something to tell the agent.
async fn wait(sched: Arc<Scheduler>, caller: RunCaller, id: String, limit: Duration) -> anyhow::Result<Step> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let woken = sched.sudo_wake.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        let workdir = sched.runners.workdir(&caller.run_id);
        let late = tokio::time::Instant::now() >= deadline;
        let (me, sid) = (caller.clone(), id.clone());
        let now = sched
            .db()
            .call(move |c| step(c, &me, &sid, workdir.as_deref(), late))
            .await?;
        if now != Step::Wait {
            return Ok(now);
        }
        // The run's end does not wake this, so it looks again every second.
        let next = deadline.min(tokio::time::Instant::now() + Duration::from_secs(1));
        let _ = tokio::time::timeout_at(next, woken).await;
    }
}

/// The `request_sudo` tool: asks a person, has the runner's root helper run the command once and
/// returns its output.
pub async fn request(
    st: &WorkerState,
    caller: &RunCaller,
    runner: &str,
    command: String,
    reason: String,
) -> ApiResult<Value> {
    let run_as = check(&command, &reason).map_err(ApiError::BadRequest)?;
    let (me, on) = (caller.clone(), runner.to_owned());
    let id = db(st, move |c| find_or_create(c, &me, &on, &command, &reason, run_as)).await?;
    // A task of its own: a dropped connection must not leave the request half done.
    let waiting = tokio::spawn(wait(st.sched.clone(), caller.clone(), id.clone(), st.sudo_wait));
    match waiting.await.map_err(anyhow::Error::from)?? {
        // Only here, so a result whose connection is gone stays for the next call.
        Step::Done => {
            let me = caller.clone();
            let text = db(st, move |c| Ok(deliver(c, &me, &id)?)).await?;
            text.map(Value::String)
                .ok_or_else(|| ApiError::Conflict("This was already returned to another call of yours.".into()))
        }
        Step::Ended | Step::Wait => Err(ApiError::Unauthorized),
        Step::Unanswered => {
            st.sched.stop_run_soon(caller.run_id.clone(), StopReason::WaitingHuman);
            Ok(json!(
                "No admin has decided yet. The request stays in their inbox; stop now, this run ends and you will be \
                 woken with the decision. Then make exactly the same call again: if they allowed it, it runs the \
                 command and returns its output."
            ))
        }
        Step::Unfetched => Err(ApiError::Conflict(
            "This was allowed, but the root helper did not start it in time, so it did not run. The yes counts for a \
             day: make the same call again."
                .into(),
        )),
        Step::StillRunning => Ok(json!(
            "The command was allowed and is still running. Make exactly the same call again to wait for its output."
        )),
    }
}

/// The result for the agent, once. `None`: another call got it.
fn deliver(c: &Connection, caller: &RunCaller, id: &str) -> anyhow::Result<Option<String>> {
    let now = now_ms();
    let taken = c.execute(
        "UPDATE sudo_commands SET delivered_ms=?2 WHERE id=?1 AND state='done' AND delivered_ms IS NULL",
        params![id, now],
    )?;
    if taken == 0 {
        return Ok(None);
    }
    Ok(Some(c.query_row(
        "SELECT s.run_id, s.exit_code, s.signal, s.note, s.output, s.finished_ms, a.status, a.reason, a.decided_by
         FROM sudo_commands s JOIN approvals a ON a.id=s.id WHERE s.id=?1",
        [id],
        |r| {
            let (code, signal): (Option<i64>, Option<i64>) = (r.get(1)?, r.get(2)?);
            let (note, output): (Option<String>, Option<String>) = (r.get(3)?, r.get(4)?);
            if r.get::<_, String>(6)? == "denied" && r.get::<_, Option<String>>(8)?.is_some() {
                let why: Option<String> = r.get(7)?;
                return Ok(format!("A person denied this. {}", why.unwrap_or_default())
                    .trim()
                    .to_owned());
            }
            let mut lines = Vec::new();
            if r.get::<_, String>(0)? != caller.run_id {
                let minutes = (now - r.get::<_, Option<i64>>(5)?.unwrap_or(now)) / 60_000;
                lines.push(format!(
                    "This is from an earlier run of yours: it ended {minutes} minutes ago."
                ));
            }
            lines.extend(note);
            lines.extend(code.map(|n| format!("Exit code: {n}")));
            lines.extend(signal.map(|n| format!("Ended by signal {n}")));
            lines.extend(output.map(|o| match o.as_str() {
                "" => "It printed nothing.".to_owned(),
                o => format!("Output (its end, if it was long):\n{o}"),
            }));
            Ok(lines.join("\n"))
        },
    )?))
}

/// Whether `id` is a sudo request, and if so, whether a call is waiting for its decision (which
/// then needs no new run).
pub fn waiting(c: &Connection, id: &str) -> anyhow::Result<Option<bool>> {
    Ok(c.query_row(
        "SELECT s.state='asked' AND EXISTS(SELECT 1 FROM runs r WHERE r.id=s.run_id AND r.status='running')
         FROM sudo_commands s WHERE s.id=?1",
        [id],
        |r| r.get(0),
    )
    .optional()?)
}

/// A person denied `id`: nothing runs, and the agent is told.
pub fn deny(c: &Connection, id: &str) -> anyhow::Result<()> {
    c.execute(
        "UPDATE sudo_commands SET state='done', finished_ms=?2 WHERE id=?1 AND state<>'done'",
        params![id, now_ms()],
    )?;
    Ok(())
}

/// Ends a command nobody may run any more: `note` is what its agent is told. A request still
/// waiting for a person is refused with it, so nobody can say yes to something that cannot run.
fn close(c: &Connection, id: &str, note: &str, now: i64) -> anyhow::Result<()> {
    c.execute(
        "UPDATE sudo_commands SET state='done', note=?2, finished_ms=?3 WHERE id=?1 AND state<>'done'",
        params![id, note, now],
    )?;
    c.execute(
        "UPDATE approvals SET status='denied', reason=?2, decided_ms=?3 WHERE id=?1 AND status='pending'",
        params![id, note, now],
    )?;
    Ok(())
}

/// Resolves a task's `sudo` inbox item once none of its requests waits for a person.
pub fn settle_inbox(c: &Connection, task_id: &str) -> anyhow::Result<()> {
    c.execute(
        "UPDATE inbox SET resolved_ms=?2 WHERE task_id=?1 AND kind='sudo' AND resolved_ms IS NULL
         AND NOT EXISTS(SELECT 1 FROM sudo_commands s JOIN approvals a ON a.id=s.id
                        WHERE a.task_id=?1 AND a.status='pending')",
        params![task_id, now_ms()],
    )?;
    Ok(())
}

/// Closes every unfinished command of `runner`: a new VM must not run the old one's. An agent
/// whose run ended while it waited for a person is woken, because no decision will wake it.
pub fn close_open(c: &Connection, runner: &str, note: &str) -> anyhow::Result<()> {
    let now = now_ms();
    let open: Vec<(String, String, String, bool)> = c
        .prepare(
            "SELECT s.id, a.task_id, a.agent_id, s.state='parked' AND a.status='pending'
             FROM sudo_commands s JOIN approvals a ON a.id=s.id WHERE s.runner=?1 AND s.state<>'done'",
        )?
        .query_map([runner], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (id, task, agent, waits) in open {
        close(c, &id, note, now)?;
        settle_inbox(c, &task)?;
        if waits {
            store::enqueue_run(c, &agent, &task, "approval", 1, now)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::worker::mcp::tests::{Fx, call, fx_with, human, queued_triggers, task_status, text};

    const LONG: Duration = Duration::from_secs(30);
    const SHORT: Duration = Duration::from_millis(300);
    const WORKDIR: &str = "/Users/admin/hyperhq/tasks/t/repo";

    async fn sql(fx: &Fx, q: &str) {
        let q = q.to_owned();
        fx.st.sched.db().call(move |c| Ok(c.execute_batch(&q)?)).await.unwrap();
        fx.st.sched.sudo_wake.notify_waiters();
    }

    async fn one<T: rusqlite::types::FromSql + Send + 'static>(fx: &Fx, q: &str) -> T {
        let q = q.to_owned();
        let db = fx.st.sched.db();
        db.call(move |c| Ok(c.query_row(&q, [], |r| r.get(0))?)).await.unwrap()
    }

    /// `run` is live on runner `mac`.
    async fn on_mac(fx: &Fx, run: &str) {
        sql(fx, &format!("UPDATE runs SET runner='mac' WHERE id='{run}'")).await;
        fx.st
            .sched
            .runners
            .start_remote(run, "mac", json!({"workdir": WORKDIR}));
    }

    /// `lead`'s run on runner `mac`, whose helper is online; admin `adm` and member `m`.
    async fn mac(wait: Duration) -> Fx {
        let fx = fx_with(wait).await;
        sql(
            &fx,
            &format!(
                "INSERT INTO runners(name, created_ms, root_last_poll_ms) VALUES('mac', 0, {});
                 INSERT INTO members(user_id, name, role, created_ms) VALUES('adm', 'Adm', 'admin', 0), ('m', 'M', 'member', 0);",
                now_ms()
            ),
        )
        .await;
        on_mac(&fx, &fx.run).await;
        fx
    }

    /// Ends the running run of the fixture's task and starts the agent's next one there.
    async fn next_run(fx: &Fx) -> (String, String) {
        let t = fx.task.clone();
        let (token, hash) = crate::auth::new_token();
        let (old, new) = fx
            .st
            .sched
            .db()
            .call(move |c| {
                let (old, agent): (String, String) = c.query_row(
                    "SELECT id, agent_id FROM runs WHERE task_id=?1 AND status='running'",
                    [&t],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                c.execute("UPDATE runs SET status='finished', token_hash=NULL WHERE id=?1", [&old])?;
                store::enqueue_run(c, &agent, &t, "comment", 1, 0)?;
                let new: String =
                    c.query_row("SELECT id FROM runs WHERE task_id=?1 AND status='queued'", [&t], |r| {
                        r.get(0)
                    })?;
                store::mark_running(c, &new)?;
                c.execute("UPDATE runs SET token_hash=?2 WHERE id=?1", params![new, hash])?;
                Ok((old, new))
            })
            .await
            .unwrap();
        fx.st.sched.runners.forget(&old);
        on_mac(fx, &new).await;
        (new, token)
    }

    async fn ask(fx: &Fx, token: &str, command: &str) -> Value {
        call(
            fx,
            token,
            "request_sudo",
            json!({"command": command, "reason": "to test the package"}),
        )
        .await
        .1
    }

    /// The id of the oldest request waiting for a person, once there is one.
    async fn pending(fx: &Fx) -> String {
        for _ in 0..500 {
            let (_, list) = human(fx, "GET", "/approvals", Value::Null).await;
            if let Some(a) = list.as_array().unwrap().iter().rfind(|a| a["status"] == "pending") {
                return a["id"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no request is pending");
    }

    async fn decide(fx: &Fx, id: &str, body: Value) -> StatusCode {
        human(fx, "POST", &format!("/approvals/{id}/decide"), body).await.0
    }

    async fn allow(fx: &Fx) -> String {
        let id = pending(fx).await;
        assert_eq!(decide(fx, &id, json!({"allow": true})).await, StatusCode::NO_CONTENT);
        id
    }

    /// Plays the helper's fetch: the next `ready` command becomes `running`.
    async fn fetch(fx: &Fx) -> (String, String, String, String) {
        for _ in 0..500 {
            let got = fx
                .st
                .sched
                .db()
                .call(|c| {
                    use rusqlite::OptionalExtension;
                    Ok(c.query_row(
                        "UPDATE sudo_commands SET state='running' WHERE state='ready' RETURNING id, command, run_as, workdir",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()?)
                })
                .await
                .unwrap();
            if let Some(got) = got {
                return got;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no command is ready");
    }

    async fn finish(fx: &Fx, id: &str, output: &str) {
        let now = now_ms();
        sql(
            fx,
            &format!("UPDATE sudo_commands SET state='done', exit_code=0, output='{output}', finished_ms={now} WHERE id='{id}'"),
        )
        .await;
    }

    /// Plays the helper: runs the next `ready` command, which prints `output`.
    async fn helper(fx: &Fx, output: &str) -> (String, String, String, String) {
        let got = fetch(fx).await;
        finish(fx, &got.0, output).await;
        got
    }

    async fn offered(fx: &Fx, token: &str) -> bool {
        let req = Request::builder()
            .uri("/mcp/tools")
            .header("authorization", format!("Run {token}"))
            .body(Body::empty())
            .unwrap();
        let body = fx.app.clone().oneshot(req).await.unwrap().into_body();
        let tools: Value = serde_json::from_slice(&body.collect().await.unwrap().to_bytes()).unwrap();
        tools.as_array().unwrap().iter().any(|t| t["name"] == "request_sudo")
    }

    #[test]
    fn sudo_text_is_one_visible_line() {
        assert!(check("installer -pkg 'a b.pkg' -target /", "to test it: ünïcode is fine").is_ok());
        assert!(check(&"x".repeat(1000), &"y".repeat(300)).is_ok());
        for bad in [
            "",
            "   ",
            "id\nrm -rf x",
            "id\r",
            "a\tb",
            "a\u{1b}[2K",
            "a\u{202e}b",
            "a\u{200b}b",
            "é",
            "a\u{7f}",
            "a\0",
        ] {
            assert!(check(bad, "why").is_err(), "{bad:?}");
        }
        assert!(check(&"x".repeat(1001), "why").is_err());
        for bad in [
            "",
            " ",
            "a\nb",
            "a\u{202e}b",
            "a\u{2066}b",
            "a\u{200b}b",
            "a\u{feff}b",
            "a\u{ad}b",
            "a\u{2028}b",
            "a\u{e0041}b",
        ] {
            assert!(check("id", bad).is_err(), "{bad:?}");
        }
        assert!(check("id", &"y".repeat(301)).is_err());
    }

    #[test]
    fn brew_runs_as_admin_and_the_rest_as_root() {
        for c in ["brew install jq", "/opt/homebrew/bin/brew x", "  brew x", "brew"] {
            assert_eq!(check(c, "why"), Ok("admin"), "{c}");
        }
        for c in [
            "brewx",
            "cd x && brew y",
            "sudo brew x",
            "/tmp/brew x",
            "FOO=1 brew x",
            "brew;id",
        ] {
            assert_eq!(check(c, "why"), Ok("root"), "{c}");
        }
    }

    #[tokio::test]
    async fn request_sudo_is_offered_only_on_a_runner() {
        let fx = fx_with(SHORT).await;
        assert!(!offered(&fx, &fx.token).await, "not on the server");
        let v = ask(&fx, &fx.token, "id").await;
        assert_eq!(v["isError"], true, "nor may it be called there");
        let fx = mac(SHORT).await;
        assert!(offered(&fx, &fx.token).await);
        for kind in ["trigger='mention'", "kind='chat'"] {
            let fx = mac(SHORT).await;
            sql(&fx, &format!("UPDATE runs SET {kind}")).await;
            assert!(!offered(&fx, &fx.token).await, "{kind}");
            let v = ask(&fx, &fx.token, "id").await;
            assert_eq!(v["isError"], true, "{kind}");
            let n: i64 = one(&fx, "SELECT COUNT(*) FROM approvals").await;
            assert_eq!(n, 0, "{kind}");
        }
    }

    #[tokio::test]
    async fn request_sudo_needs_an_online_helper() {
        let fx = mac(LONG).await;
        for last in ["NULL", "1"] {
            sql(&fx, &format!("UPDATE runners SET root_last_poll_ms={last}")).await;
            let v = ask(&fx, &fx.token, "id").await;
            assert_eq!(v["isError"], true);
            assert!(text(&v).contains("helper"), "{v}");
        }
        let n: i64 = one(&fx, "SELECT COUNT(*) FROM approvals").await;
        assert_eq!(n, 0, "nobody is asked for something that cannot run");
    }

    #[tokio::test]
    async fn an_allowed_command_returns_its_output() {
        let fx = mac(LONG).await;
        let (v, got) = tokio::join!(ask(&fx, &fx.token, "brew install jq"), async {
            allow(&fx).await;
            helper(&fx, "installed").await
        });
        assert_eq!(
            (got.1.as_str(), got.2.as_str(), got.3.as_str()),
            ("brew install jq", "admin", WORKDIR)
        );
        assert_eq!(v["isError"], false, "{v}");
        assert!(
            text(&v).contains("Exit code: 0") && text(&v).contains("installed"),
            "{v}"
        );
        assert!(queued_triggers(&fx).await.is_empty(), "the call has the answer");
        let detail: String = one(&fx, "SELECT detail FROM audit WHERE action='sudo.request'").await;
        assert!(detail.contains("brew install jq"), "{detail}");
        let open: i64 = one(
            &fx,
            "SELECT COUNT(*) FROM inbox WHERE kind='sudo' AND resolved_ms IS NULL",
        )
        .await;
        assert_eq!(open, 0);
    }

    #[tokio::test]
    async fn a_denied_one_returns_the_refusal() {
        let fx = mac(LONG).await;
        let (v, _) = tokio::join!(ask(&fx, &fx.token, "id"), async {
            let id = pending(&fx).await;
            let no = json!({"allow": false, "reason": "use the local copy"});
            assert_eq!(decide(&fx, &id, no).await, StatusCode::NO_CONTENT);
        });
        assert_eq!(text(&v), "A person denied this. use the local copy");
        let ready: i64 = one(&fx, "SELECT COUNT(*) FROM sudo_commands WHERE state<>'done'").await;
        assert_eq!(ready, 0);
        assert!(queued_triggers(&fx).await.is_empty());
    }

    #[tokio::test]
    async fn one_yes_is_one_run_of_the_command() {
        let fx = mac(LONG).await;
        let (a, b, _) = tokio::join!(ask(&fx, &fx.token, "id"), ask(&fx, &fx.token, "id"), async {
            allow(&fx).await;
            let got = fetch(&fx).await;
            // Both calls wait for this one.
            let n: i64 = one(&fx, "SELECT COUNT(*) FROM sudo_commands").await;
            assert_eq!(n, 1);
            finish(&fx, &got.0, "uid=0").await;
        });
        let with_output = [&a, &b].iter().filter(|v| text(v).contains("uid=0")).count();
        assert_eq!(with_output, 1, "{a} {b}");
        assert!([&a, &b].iter().any(|v| text(v).contains("another call")), "{a} {b}");
        // The same command again needs a new yes.
        let (c, _) = tokio::join!(ask(&fx, &fx.token, "id"), async {
            let id = pending(&fx).await;
            assert_eq!(decide(&fx, &id, json!({"allow": false})).await, StatusCode::NO_CONTENT);
        });
        assert!(text(&c).contains("denied"), "{c}");
    }

    #[tokio::test]
    async fn a_yes_is_bound_to_agent_task_runner_and_command_and_ends_after_a_day() {
        // A yes for `id` that nobody used; then the same call with one thing changed.
        for (change, command) in [
            (
                "UPDATE approvals SET agent_id=(SELECT id FROM agents WHERE name='helper')",
                "id",
            ),
            (
                "UPDATE approvals SET task_id=(SELECT id FROM tasks WHERE title='other')",
                "id",
            ),
            ("UPDATE sudo_commands SET runner='other'", "id"),
            ("UPDATE approvals SET decided_ms=decided_ms-86400001", "id"),
            ("SELECT 1", "id -u"),
        ] {
            let fx = mac(SHORT).await;
            assert!(text(&ask(&fx, &fx.token, "id").await).contains("No admin"));
            allow(&fx).await;
            sql(&fx, change).await;
            let (_, token) = next_run(&fx).await;
            ask(&fx, &token, command).await;
            let n: i64 = one(&fx, "SELECT COUNT(*) FROM approvals WHERE status='pending'").await;
            assert_eq!(n, 1, "needs its own yes: {change} {command}");
            let ready: i64 = one(&fx, "SELECT COUNT(*) FROM sudo_commands WHERE state='ready'").await;
            assert_eq!(ready, 0, "{change}");
        }
    }

    #[tokio::test]
    async fn without_an_answer_the_run_ends_and_a_later_yes_wakes_it() {
        let fx = mac(SHORT).await;
        let v = ask(&fx, &fx.token, "id").await;
        assert!(text(&v).contains("stop now"), "{v}");
        assert_eq!(task_status(&fx).await, "blocked");
        let state: String = one(&fx, "SELECT state FROM sudo_commands").await;
        assert_eq!(state, "parked");
        allow(&fx).await;
        assert_eq!(queued_triggers(&fx).await, ["approval"]);
        let (run, token) = next_run(&fx).await;
        let (v, got) = tokio::join!(ask(&fx, &token, "id"), helper(&fx, "uid=0"));
        assert_eq!(got.1, "id");
        assert!(text(&v).contains("uid=0"), "{v}");
        let by: String = one(&fx, "SELECT run_id FROM sudo_commands").await;
        assert_eq!(by, run);
    }

    #[tokio::test]
    async fn a_yes_during_the_call_starts_no_second_run() {
        let fx = mac(LONG).await;
        let (v, _) = tokio::join!(ask(&fx, &fx.token, "id"), async {
            allow(&fx).await;
            // Before the output is there: the waiting call gets the answer, not a new run.
            assert!(queued_triggers(&fx).await.is_empty());
            helper(&fx, "uid=0").await
        });
        assert!(text(&v).contains("uid=0"), "{v}");
        assert!(queued_triggers(&fx).await.is_empty());
    }

    #[tokio::test]
    async fn a_request_whose_run_ended_is_parked_and_blocks_its_task() {
        for (status, want) in [("in_progress", "blocked"), ("done", "done"), ("cancelled", "cancelled")] {
            let fx = mac(LONG).await;
            let (v, _) = tokio::join!(ask(&fx, &fx.token, "id"), async {
                pending(&fx).await;
                sql(
                    &fx,
                    &format!("UPDATE tasks SET status='{status}'; UPDATE runs SET status='finished'"),
                )
                .await;
            });
            assert_eq!(v["isError"], true, "{v}");
            let state: String = one(&fx, "SELECT state FROM sudo_commands").await;
            assert_eq!((state.as_str(), task_status(&fx).await.as_str()), ("parked", want));
            allow(&fx).await;
            assert_eq!(
                queued_triggers(&fx).await,
                ["approval"],
                "nobody waits, so the yes wakes it"
            );
        }
    }

    #[tokio::test]
    async fn a_yes_the_helper_does_not_fetch_stays_valid() {
        let fx = mac(Duration::from_millis(1500)).await;
        let (v, _) = tokio::join!(ask(&fx, &fx.token, "id"), allow(&fx));
        assert_eq!(v["isError"], true, "{v}");
        let state: String = one(&fx, "SELECT state FROM sudo_commands").await;
        assert_eq!(state, "parked", "it must not start when nobody waits for it");
        let (v, _) = tokio::join!(ask(&fx, &fx.token, "id"), helper(&fx, "uid=0"));
        assert!(text(&v).contains("uid=0"), "{v}");
    }

    #[tokio::test]
    async fn a_long_command_goes_on_and_the_same_call_fetches_its_output() {
        let fx = mac(Duration::from_millis(1500)).await;
        let (v, got) = tokio::join!(ask(&fx, &fx.token, "id"), async {
            allow(&fx).await;
            fetch(&fx).await
        });
        assert!(text(&v).contains("still running"), "{v}");
        assert_eq!(v["isError"], false, "the run goes on: {v}");
        let status: String = one(&fx, "SELECT status FROM runs").await;
        assert_eq!(status, "running");
        finish(&fx, &got.0, "uid=0").await;
        let v = ask(&fx, &fx.token, "id").await;
        assert!(text(&v).contains("uid=0"), "{v}");
        let n: i64 = one(&fx, "SELECT COUNT(*) FROM sudo_commands").await;
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn a_new_run_gets_the_old_runs_result_but_does_not_keep_its_command_alive() {
        let fx = mac(SHORT).await;
        ask(&fx, &fx.token, "id").await;
        allow(&fx).await;
        let (old, token) = next_run(&fx).await;
        let (v, got) = tokio::join!(ask(&fx, &token, "id"), fetch(&fx));
        assert!(text(&v).contains("still running"), "{v}");
        let (_, token) = next_run(&fx).await;
        let v = ask(&fx, &token, "id").await;
        assert!(text(&v).contains("still running"), "{v}");
        let by: String = one(&fx, "SELECT run_id FROM sudo_commands").await;
        assert_eq!(by, old, "the new run must not undo the cancel");
        finish(&fx, &got.0, "half done").await;
        let v = ask(&fx, &token, "id").await;
        assert!(
            text(&v).contains("half done") && text(&v).contains("earlier run"),
            "{v}"
        );

        // A result nobody fetched for a day is not returned as if it were new.
        let fx = mac(SHORT).await;
        ask(&fx, &fx.token, "id").await;
        let id = allow(&fx).await;
        finish(&fx, &id, "old news").await;
        sql(&fx, "UPDATE sudo_commands SET finished_ms=finished_ms-86400001").await;
        let (_, token) = next_run(&fx).await;
        let v = ask(&fx, &token, "id").await;
        assert!(!text(&v).contains("old news"), "{v}");
        let n: i64 = one(&fx, "SELECT COUNT(*) FROM approvals WHERE status='pending'").await;
        assert_eq!(n, 1, "{v}");
    }

    #[tokio::test]
    async fn only_an_admin_decides_a_sudo_request() {
        let fx = mac(SHORT).await;
        ask(&fx, &fx.token, "id").await;
        let id = pending(&fx).await;
        let uri = format!("/approvals/{id}/decide");
        let as_user = |user: &'static str| {
            Request::builder()
                .method("POST")
                .uri(&uri)
                .header("content-type", "application/json")
                .header("x-hyperhq-front", "front")
                .header("x-hyperhq-user-id", user)
                .header("x-hyperhq-user-name", user)
                .header("x-hyperhq-instance-admin", "0")
                .body(Body::from(r#"{"allow": true}"#))
                .unwrap()
        };
        let m = fx.app.clone().oneshot(as_user("m")).await.unwrap().status();
        assert_eq!(m, StatusCode::FORBIDDEN, "may work on the task, but is no admin");
        let key = "ghq_sk_lab_x";
        sql(
            &fx,
            &format!(
                "INSERT INTO service_keys(id, name, scopes, token_hash, created_by, created_ms)
                 VALUES('k', 'k', '[\"write_tasks\",\"manage_company\",\"manage_agents\"]', '{}', 'adm', 0)",
                crate::auth::sha256_hex(key)
            ),
        )
        .await;
        let by_key = Request::builder()
            .method("POST")
            .uri(&uri)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {key}"))
            .body(Body::from(r#"{"allow": true}"#))
            .unwrap();
        let k = fx.app.clone().oneshot(by_key).await.unwrap().status();
        assert_eq!(k, StatusCode::FORBIDDEN, "a program is no person");
        let status: String = one(&fx, "SELECT status FROM approvals").await;
        assert_eq!(status, "pending");
        let adm = fx.app.clone().oneshot(as_user("adm")).await.unwrap().status();
        assert_eq!(adm, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn an_approve_call_named_request_sudo_never_runs_as_root() {
        let fx = mac(SHORT).await;
        let args = json!({"tool_name": "request_sudo", "input": {"command": "id", "run_as": "root", "runner": "mac"}});
        call(&fx, &fx.token, "approve", args).await;
        let (_, list) = human(&fx, "GET", "/approvals", Value::Null).await;
        assert_eq!(list[0]["sudo"], Value::Null, "it looks like any other approval");
        allow(&fx).await;
        let n: i64 = one(&fx, "SELECT COUNT(*) FROM sudo_commands").await;
        assert_eq!(n, 0);
        // And its yes is not one for the real tool.
        let (_, token) = next_run(&fx).await;
        ask(&fx, &token, "id").await;
        let (_, list) = human(&fx, "GET", "/approvals", Value::Null).await;
        let asked = list
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["status"] == "pending")
            .unwrap();
        assert_eq!(
            asked["sudo"],
            json!({"runner": "mac", "run_as": "root", "reason": "to test the package", "decidable": true})
        );
        assert_eq!(asked["input"]["command"], "id");
    }

    #[tokio::test]
    async fn a_reminder_for_an_approval_never_carries_a_sudo_request() {
        let fx = mac(SHORT).await;
        ask(&fx, &fx.token, "id").await;
        let sudo = pending(&fx).await;
        let bash = json!({"tool_name": "Bash", "input": {"command": "make"}});
        call(&fx, &fx.token, "approve", bash).await;
        sql(&fx, "UPDATE inbox SET created_ms=1; DELETE FROM notifications").await;
        fx.st
            .sched
            .db()
            .call(|c| crate::worker::notify::escalate(c, now_ms()))
            .await
            .unwrap();
        let kinds: String = one(&fx, "SELECT GROUP_CONCAT(DISTINCT kind) FROM notifications").await;
        assert_eq!(kinds, "approval", "the admins heard of the sudo request at once");
        let refs: String = one(&fx, "SELECT GROUP_CONCAT(DISTINCT ref_id) FROM notifications").await;
        assert_ne!(refs, sudo);
    }

    #[tokio::test]
    async fn a_pending_sudo_request_does_not_keep_the_approval_item_open() {
        let fx = mac(SHORT).await;
        ask(&fx, &fx.token, "id").await;
        let sudo = pending(&fx).await;
        let bash = json!({"tool_name": "Bash", "input": {"command": "make"}});
        call(&fx, &fx.token, "approve", bash).await;
        let other: String = one(&fx, &format!("SELECT id FROM approvals WHERE id<>'{sudo}'")).await;
        assert_eq!(
            decide(&fx, &other, json!({"allow": true})).await,
            StatusCode::NO_CONTENT
        );
        let open = "SELECT GROUP_CONCAT(kind) FROM inbox WHERE resolved_ms IS NULL";
        assert_eq!(one::<String>(&fx, open).await, "sudo");
        assert_eq!(decide(&fx, &sudo, json!({"allow": true})).await, StatusCode::NO_CONTENT);
        assert_eq!(one::<Option<String>>(&fx, open).await, None);
    }

    #[tokio::test]
    async fn sudo_requests_notify_the_admins() {
        for (command, buttons) in [("x".repeat(300), true), ("x".repeat(301), false)] {
            let fx = mac(SHORT).await;
            // The member leads the task's department and created the task.
            sql(
                &fx,
                "UPDATE departments SET lead_user_id='m';
                 UPDATE tasks SET created_by_kind='human', created_by_id='m'",
            )
            .await;
            ask(&fx, &fx.token, &command).await;
            let id = pending(&fx).await;
            let who: String = one(&fx, "SELECT GROUP_CONCAT(user_id) FROM notifications WHERE kind='sudo'").await;
            assert_eq!(who, "adm");
            let ref_id: Option<String> = one(&fx, "SELECT ref_id FROM notifications WHERE kind='sudo'").await;
            assert_eq!(
                ref_id,
                buttons.then_some(id),
                "buttons only when the message shows the whole command"
            );
            let message: String = one(&fx, "SELECT message FROM inbox WHERE kind='sudo'").await;
            assert_eq!(
                message,
                format!("lead wants to run as root on mac: {command}\nReason: to test the package")
            );
            let item: String = one(&fx, "SELECT id FROM inbox WHERE kind='sudo'").await;
            let (s, _) = human(&fx, "POST", &format!("/inbox/{item}/dismiss"), Value::Null).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "it needs a decision");
        }
    }
}
