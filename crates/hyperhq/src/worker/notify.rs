//! The notification outbox (spec §12). Inbox items for a person, and shared ones for the company's
//! admins, become outbox rows in the same transaction; a loop hands them to the front, which
//! sends them on each person's channels. Repeats of the same (person, kind, task) within an hour
//! are not sent again; the inbox count still rises.

use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::store;
use crate::db::{Db, new_id, now_ms};
use crate::uds::{Client, Response};

const REPEAT_WINDOW_MS: i64 = 60 * 60 * 1000;
const BATCH: i64 = 50;
/// After this many failed hand-overs a message is dropped (the inbox item stays).
const MAX_ATTEMPTS: i64 = 20;

/// Approvals ask the lead of the task's department first (org model spec §5).
const APPROVALS: &[&str] = &["approval", "plan", "mail"];
const ESCALATE_AFTER_MS: i64 = 24 * REPEAT_WINDOW_MS;

/// Queues a message for `user`, or, when the item is shared, for every company admin and, if it
/// asks for a decision (a question, approval, plan, mail, agent change), for the person who
/// created its task. Run failures and sync conflicts are the admins' to handle. An approval goes
/// to the person leading the task's department instead of the admins, who hear of it at once only
/// when nobody leads it (and after a day otherwise, see `escalate`). A sudo request is always
/// the admins' alone: only they can decide it.
pub fn queue(c: &Connection, user: Option<&str>, kind: &str, task: Option<&str>, message: &str) -> anyhow::Result<()> {
    queue_ref(c, user, kind, task, None, message)
}

/// `queue` for an item about one decidable thing (`ref_id`: an approval, plan, mail, gate
/// request, agent change or held task, or `<inbox id>:<updated_ms>` for a question with options),
/// which Telegram offers to decide with buttons. Each one is sent: the repeat window is per item.
pub fn queue_ref(
    c: &Connection,
    user: Option<&str>,
    kind: &str,
    task: Option<&str>,
    ref_id: Option<&str>,
    message: &str,
) -> anyhow::Result<()> {
    let recipients: Vec<String> = match user {
        Some(u) => vec![u.to_owned()],
        None => {
            let lead = match task.filter(|_| APPROVALS.contains(&kind)) {
                Some(t) => super::departments::lead_of_task(c, t)?,
                None => None,
            };
            c.prepare(
                "SELECT user_id FROM members WHERE role='admin' AND ?3 IS NULL
                 UNION
                 SELECT ?3 WHERE ?3 IS NOT NULL
                 UNION
                 SELECT m.user_id FROM tasks t JOIN members m ON m.user_id=t.created_by_id
                 WHERE t.id=?1 AND t.created_by_kind='human'
                   AND ?2 IN ('question', 'approval', 'plan', 'mail', 'agent_change')",
            )?
            .query_map(params![task, kind, lead], |r| r.get(0))?
            .collect::<Result<_, _>>()?
        }
    };
    let now = now_ms();
    for u in recipients {
        let recent: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM notifications WHERE user_id=?1 AND kind=?2 AND task_id IS ?3 AND ref_id IS ?5 AND created_ms>?4)",
            params![u, kind, task, now - REPEAT_WINDOW_MS, ref_id],
            |r| r.get(0),
        )?;
        if !recent {
            c.execute(
                "INSERT INTO notifications(id, user_id, kind, task_id, message, created_ms, ref_id) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![new_id(), u, kind, task, message, now, ref_id],
            )?;
        }
    }
    Ok(())
}

/// With `subtask_notices: lead`, a notice about a sub-task that its coordinator (the agent doing
/// the parent task) can look into goes to that agent instead of to people: a comment on the parent
/// and a wake. The inbox item stays, but nobody is sent it. False, with nothing done, when the
/// setting is off or no such agent would run now: people must hear of it then, since sub-tasks
/// that are stuck never wake the parent by themselves. Never for what only a person can decide.
pub fn tell_coordinator(c: &Connection, kind: &str, task: &str, run: &str, message: &str) -> anyhow::Result<bool> {
    let found: Option<(String, String, String, Option<String>)> = c
        .query_row(
            "SELECT p.id, a.id, t.title, t.project_id FROM tasks t
             JOIN tasks p ON p.id=t.parent_task_id JOIN agents a ON a.id=p.assignee_agent_id
             WHERE t.id=?1 AND a.paused=0 AND t.assignee_agent_id IS NOT a.id
               AND p.status NOT IN ('done', 'cancelled', 'blocked')",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((parent, agent, title, project)) = found else {
        return Ok(false);
    };
    if super::domain::setting(c, "subtask_notices", project.as_deref())? != "lead"
        || super::domain::has_open_dependencies(c, &parent)?
    {
        return Ok(false);
    }
    store::upsert_item(c, kind, Some(task), Some(run), message)?;
    let body = format!(
        "Sub-task {title:?} ({task}): {message}\n\nFor the agent coordinating this task: look into it with get_task \
         and get_comments. If its result is good, set that sub-task to done; otherwise comment there what is \
         missing, or ask a person with ask_human. Do not set this task to done while sub-tasks are open."
    );
    store::insert_comment(c, &parent, "system", None, &body)?;
    store::enqueue_run(c, &agent, &parent, "agent_comment", 1, now_ms())?;
    Ok(true)
}

/// Ends the repeat window of `kind` on `task` for everyone, so the next item of that kind is sent
/// at once (a follow-up question right after an answer). Only sent rows go: an unsent one is still
/// being handed over.
pub fn reset_repeats(c: &Connection, kind: &str, task: &str) -> anyhow::Result<()> {
    c.execute(
        "DELETE FROM notifications WHERE kind=?1 AND task_id=?2 AND sent_ms IS NOT NULL",
        params![kind, task],
    )?;
    Ok(())
}

/// An approval nobody decided within a day reaches the admins too, once (org model spec §5).
pub fn escalate(c: &Connection, now: i64) -> anyhow::Result<usize> {
    let due: Vec<(String, String, Option<String>, String)> = c
        .prepare(
            "SELECT id, kind, task_id, message FROM inbox
             WHERE resolved_ms IS NULL AND escalated=0 AND created_ms<=?1
               AND kind IN ('approval', 'plan', 'mail', 'delivery_review')",
        )?
        .query_map([now - ESCALATE_AFTER_MS], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let admins: Vec<String> = c
        .prepare("SELECT user_id FROM members WHERE role='admin'")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for (id, kind, task, message) in &due {
        // The oldest open one, so the admins get buttons too (for an approval: `shown_approval`).
        let open = match kind.as_str() {
            "plan" => Some("SELECT id FROM plans WHERE task_id=?1 AND status='pending' ORDER BY created_ms"),
            "mail" => Some("SELECT id FROM mails WHERE task_id=?1 AND status='draft' ORDER BY created_ms"),
            "delivery_review" => Some("SELECT id FROM tasks WHERE id=?1 AND held=1"),
            _ => None,
        };
        let ref_id: Option<String> = match open {
            Some(q) => c.query_row(q, [task], |r| r.get(0)).optional()?,
            None if kind == "approval" => shown_approval(c, task.as_deref(), message)?,
            None => None,
        };
        for admin in &admins {
            queue_ref(
                c,
                Some(admin),
                kind,
                task.as_deref(),
                ref_id.as_deref(),
                &format!("Open for a day: {message}"),
            )?;
        }
        c.execute("UPDATE inbox SET escalated=1 WHERE id=?1", [id])?;
    }
    Ok(due.len())
}

/// The task's one open request, if `message` (the newest card's text) shows it whole: Allow must
/// never cover a request the message does not show. Never a sudo request (`sudo_commands`).
fn shown_approval(c: &Connection, task: Option<&str>, message: &str) -> anyhow::Result<Option<String>> {
    let open: Vec<(String, String, String)> = c
        .prepare(
            "SELECT id, tool_name, input FROM approvals WHERE task_id=?1 AND status='pending'
             AND id NOT IN (SELECT id FROM sudo_commands)",
        )?
        .query_map([task], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    Ok(match open.as_slice() {
        // `approvals::file` writes "… {tool}: {input}", the input only when it is not cut.
        [(id, tool, input)] if message.ends_with(&format!(" {tool}: {input}")) => Some(id.clone()),
        _ => None,
    })
}

#[derive(Debug, Serialize)]
pub struct Outgoing {
    pub id: String,
    pub user_id: String,
    pub kind: String,
    pub task_id: Option<String>,
    pub ref_id: Option<String>,
    pub message: String,
    /// The options of the question it is about, while that wording (`ref_id`) is still open.
    pub choices: Option<super::store::Choices>,
}

pub fn pending(c: &Connection, now: i64) -> anyhow::Result<Vec<Outgoing>> {
    let mut q = c.prepare(
        "SELECT n.id, n.user_id, n.kind, n.task_id, n.message, n.ref_id, i.choices
         FROM notifications n LEFT JOIN inbox i
           ON n.kind='question' AND n.ref_id = i.id || ':' || i.updated_ms AND i.resolved_ms IS NULL
         WHERE n.sent_ms IS NULL AND n.next_ms<=?1 ORDER BY n.created_ms LIMIT ?2",
    )?;
    Ok(q.query_map(params![now, BATCH], |r| {
        Ok(Outgoing {
            id: r.get(0)?,
            user_id: r.get(1)?,
            kind: r.get(2)?,
            task_id: r.get(3)?,
            message: r.get(4)?,
            ref_id: r.get(5)?,
            choices: super::store::choices_of(r, 6)?,
        })
    })?
    .collect::<Result<_, _>>()?)
}

pub fn mark_sent(c: &Connection, ids: &[String], now: i64) -> anyhow::Result<()> {
    for id in ids {
        c.execute("UPDATE notifications SET sent_ms=?2 WHERE id=?1", params![id, now])?;
    }
    // Rows are needed only for the repeat window; keep a day for looking back.
    c.execute(
        "DELETE FROM notifications WHERE sent_ms IS NOT NULL AND created_ms<?1",
        [now - 24 * REPEAT_WINDOW_MS],
    )?;
    Ok(())
}

/// Backs off 10 s, 20 s, … up to an hour; gives up after `MAX_ATTEMPTS` (sent_ms = 0).
pub fn mark_failed(c: &Connection, ids: &[String], now: i64) -> anyhow::Result<()> {
    for id in ids {
        let attempts: i64 = c.query_row("SELECT attempts+1 FROM notifications WHERE id=?1", [id], |r| r.get(0))?;
        let wait = (10_000i64 << attempts.min(12)).min(REPEAT_WINDOW_MS);
        c.execute(
            "UPDATE notifications SET attempts=?2, next_ms=?3, sent_ms=CASE WHEN ?2>=?4 THEN 0 END WHERE id=?1",
            params![id, attempts, now + wait, MAX_ATTEMPTS],
        )?;
    }
    Ok(())
}

/// Hands pending messages to the front every few seconds.
pub async fn drain_loop(db: Db, front: Client, slug: String) {
    let mut warned = false;
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let batch = match db.call(|c| pending(c, now_ms())).await {
            Ok(b) if !b.is_empty() => b,
            _ => continue,
        };
        let ids: Vec<String> = batch.iter().map(|o| o.id.clone()).collect();
        let res = front
            .post_json(
                &format!("/internal/companies/{slug}/notify"),
                &serde_json::json!({ "items": batch }),
            )
            .await;
        let retry = retry_of(&res);
        let ok = retry.is_some();
        if !ok && !warned {
            tracing::warn!(company = %slug, "front did not take notifications; retrying with backoff");
        }
        warned = !ok;
        let _ = db.call(move |c| settle(c, ids, retry, now_ms())).await;
    }
}

/// The front names the items that reached none of their person's channels; everything else is
/// done. 202 (an older front) means all done; a 200 must name what to retry. `None`: no usable
/// answer, so the whole batch is tried again later.
fn retry_of(res: &anyhow::Result<Response>) -> Option<Vec<String>> {
    match res {
        Ok(r) if r.status.as_u16() == 202 => Some(Vec::new()),
        Ok(r) if r.status.is_success() => r
            .json::<serde_json::Value>()
            .ok()
            .and_then(|v| serde_json::from_value(v["retry"].clone()).ok()),
        _ => None,
    }
}

fn settle(c: &Connection, ids: Vec<String>, retry: Option<Vec<String>>, now: i64) -> anyhow::Result<()> {
    let retry = retry.unwrap_or_else(|| ids.clone());
    let (again, done): (Vec<String>, Vec<String>) = ids.into_iter().partition(|i| retry.contains(i));
    mark_sent(c, &done, now)?;
    mark_failed(c, &again, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    #[test]
    fn a_subtasks_notice_goes_to_its_coordinator_only_when_that_agent_hears_it() {
        use crate::worker::store;
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let sql = |q: &str| c.execute_batch(q).unwrap();
        sql("INSERT INTO members(user_id, name, role, created_ms) VALUES('a1', 'Ada', 'admin', 0);
             INSERT INTO projects(id, name, description, created_ms, department_id) VALUES('p', 'P', '', 0, 'general');");
        let agent = |n: &str| {
            store::insert_agent(&c, n, "m", "medium", "p", &Default::default())
                .unwrap()
                .id
        };
        let (lead, dev) = (agent("lead"), agent("dev"));
        let parent = store::insert_simple_task(&c, "Release", "", Some(&lead)).unwrap().id;
        let child = store::insert_simple_task(&c, "Build", "", Some(&dev)).unwrap().id;
        sql(&format!(
            "UPDATE tasks SET status='in_progress'; UPDATE tasks SET parent_task_id='{parent}', project_id='p' WHERE id='{child}';"
        ));
        let run = store::enqueue_run(&c, &dev, &child, "assignment", 1, 0)
            .unwrap()
            .unwrap();
        let tell = |task: &str| tell_coordinator(&c, "run_failing", task, &run, "failed 3 times").unwrap();
        let set = |project: &str, value: &str| {
            sql(&format!(
                "INSERT OR REPLACE INTO settings(key, project_id, value) VALUES('subtask_notices', '{project}', '{value}')"
            ))
        };
        assert!(!tell(&child), "`all` is the default");
        set("p", "lead");
        assert!(tell(&child), "a project may differ from the company");
        set("", "lead");
        set("p", "all");
        assert!(!tell(&child), "in both directions");
        sql("DELETE FROM settings WHERE project_id='p'");
        assert!(tell(&child));

        // Still in the inbox, but sent to nobody; the coordinator is told and woken once.
        let items = store::open_inbox(&c).unwrap();
        assert_eq!(
            (items.len(), items[0].kind.as_str(), items[0].count),
            (1, "run_failing", 2)
        );
        assert!(pending(&c, now_ms()).unwrap().is_empty());
        let told = store::recent_comments(&c, &parent, 10).unwrap();
        assert!(
            told[0].author_kind == "system" && told[0].body.contains("\"Build\"") && told[0].body.contains(&child),
            "{}",
            told[0].body
        );
        let woken = store::runs_for_task(&c, &parent).unwrap();
        assert_eq!((woken.len(), woken[0].agent_id == lead), (1, true));
        assert_eq!(woken[0].trigger, "agent_comment");

        // Nobody would hear it there, so people do.
        assert!(!tell(&parent), "not a sub-task");
        for (breaks, restores) in [
            (
                "UPDATE tasks SET status='blocked' WHERE id='P'",
                "UPDATE tasks SET status='in_progress' WHERE id='P'",
            ),
            (
                "UPDATE tasks SET status='done' WHERE id='P'",
                "UPDATE tasks SET status='in_progress' WHERE id='P'",
            ),
            (
                "UPDATE tasks SET assignee_agent_id=NULL WHERE id='P'",
                "UPDATE tasks SET assignee_agent_id='L' WHERE id='P'",
            ),
            (
                "UPDATE agents SET paused=1 WHERE id='L'",
                "UPDATE agents SET paused=0 WHERE id='L'",
            ),
            (
                "UPDATE tasks SET assignee_agent_id='L' WHERE id='C'",
                "UPDATE tasks SET assignee_agent_id='D' WHERE id='C'",
            ),
            (
                "INSERT INTO task_deps(task_id, depends_on) VALUES('P', 'C')",
                "DELETE FROM task_deps",
            ),
        ] {
            let fill = |q: &str| {
                q.replace("'P'", &format!("'{parent}'"))
                    .replace("'C'", &format!("'{child}'"))
                    .replace("'L'", &format!("'{lead}'"))
                    .replace("'D'", &format!("'{dev}'"))
            };
            sql(&fill(breaks));
            assert!(!tell(&child), "{breaks}");
            sql(&fill(restores));
            assert!(tell(&child), "{restores}");
        }

        // Whatever a person has to act on is sent as ever.
        for kind in [
            "question",
            "approval",
            "sudo",
            "plan",
            "mail",
            "gate",
            "agent_change",
            "delivery_review",
            "review",
            "run_failed",
            "auth_failure",
            "dependency_cancelled",
            "handover",
        ] {
            store::upsert_inbox(&c, kind, Some(&child), Some(&run), "decide").unwrap();
            assert!(pending(&c, now_ms()).unwrap().iter().any(|o| o.kind == kind), "{kind}");
        }
    }

    #[test]
    fn repeats_within_an_hour_are_queued_once_and_failures_back_off() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        c.execute("INSERT INTO members(user_id, name, role, created_ms) VALUES('a1', 'Ada', 'admin', 0), ('m1', 'Max', 'member', 0)", [])
            .unwrap();
        queue(&c, None, "run_failing", Some("t1"), "x").unwrap();
        queue(&c, None, "run_failing", Some("t1"), "x again").unwrap();
        queue(&c, Some("m1"), "task_assigned", Some("t1"), "for you").unwrap();
        let p = pending(&c, now_ms()).unwrap();
        let who: Vec<(&str, &str)> = p.iter().map(|o| (o.user_id.as_str(), o.kind.as_str())).collect();
        assert_eq!(
            who,
            [("a1", "run_failing"), ("m1", "task_assigned")],
            "shared items go to admins, once"
        );
        let ids: Vec<String> = p.iter().map(|o| o.id.clone()).collect();
        mark_failed(&c, &ids[..1], now_ms()).unwrap();
        assert_eq!(pending(&c, now_ms()).unwrap().len(), 1, "the failed one waits");
        mark_sent(&c, &ids[1..], now_ms()).unwrap();
        assert!(pending(&c, now_ms() + REPEAT_WINDOW_MS).unwrap().len() == 1);
        // A shared item on a task a member created reaches that member too.
        c.execute(
            "INSERT INTO tasks(id, title, description, status, priority, created_ms, updated_ms, created_by_kind, created_by_id, department_id)
             VALUES('t9', 't', '', 'open', 'normal', 0, 0, 'human', 'm1', 'general')",
            [],
        )
        .unwrap();
        queue(&c, None, "question", Some("t9"), "Which disk?").unwrap();
        let mut asked: Vec<String> = pending(&c, now_ms())
            .unwrap()
            .into_iter()
            .filter(|o| o.kind == "question")
            .map(|o| o.user_id)
            .collect();
        asked.sort();
        assert_eq!(asked, ["a1", "m1"]);
        queue(&c, None, "run_failing", Some("t9"), "again and again").unwrap();
        let failing: Vec<String> = pending(&c, now_ms())
            .unwrap()
            .into_iter()
            .filter(|o| o.kind == "run_failing" && o.task_id.as_deref() == Some("t9"))
            .map(|o| o.user_id)
            .collect();
        assert_eq!(failing, ["a1"], "failures are for the admins");
    }
    #[test]
    fn each_approval_is_sent_and_escalations_name_the_open_one() {
        let c = routed();
        queue_ref(&c, Some("m1"), "approval", Some("t1"), Some("a1"), "rm").unwrap();
        queue_ref(&c, Some("m1"), "approval", Some("t1"), Some("a1"), "rm again").unwrap();
        queue_ref(&c, Some("m1"), "approval", Some("t1"), Some("a2"), "mv").unwrap();
        let refs: Vec<Option<String>> = pending(&c, now_ms()).unwrap().into_iter().map(|o| o.ref_id).collect();
        assert_eq!(
            refs,
            [Some("a1".into()), Some("a2".into())],
            "one per approval, each once"
        );

        let c = routed();
        // No agent or run rows needed for this.
        c.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
        c.execute(
            "INSERT INTO approvals(id, task_id, agent_id, run_id, key, tool_name, input, status, created_ms)
             VALUES('ap', 't1', 'ag', 'r', 'k', 'Bash', '{}', 'pending', 1)",
            [],
        )
        .unwrap();
        let escalated = |message: &str| {
            c.execute("DELETE FROM inbox", []).unwrap();
            crate::worker::store::upsert_inbox(&c, "approval", Some("t1"), None, message).unwrap();
            c.execute("DELETE FROM notifications", []).unwrap();
            escalate(&c, now_ms() + 25 * REPEAT_WINDOW_MS).unwrap();
            let sent = pending(&c, now_ms()).unwrap();
            assert_eq!(sent[0].user_id, "a1");
            sent[0].ref_id.clone()
        };
        // The message shows the one open request whole: the button may decide it.
        assert_eq!(escalated("dev wants to use Bash: {}").as_deref(), Some("ap"));
        // A message that does not show it (another card's, or cut off): no button.
        assert_eq!(escalated("dev wants to use Bash: {\"command\":\"rm -rf /\"}"), None);
        assert_eq!(escalated("wants rm"), None);
        // Two open requests: whichever the button picked, the message shows only one.
        c.execute(
            "INSERT INTO approvals(id, task_id, agent_id, run_id, key, tool_name, input, status, created_ms)
             VALUES('ap2', 't1', 'ag', 'r', 'k2', 'Bash', '{}', 'pending', 2)",
            [],
        )
        .unwrap();
        assert_eq!(escalated("dev wants to use Bash: {}"), None);

        // A held task waiting a day for its review: the escalation names the task.
        let c = routed();
        c.execute("UPDATE tasks SET held=1 WHERE id='t1'", []).unwrap();
        crate::worker::store::notify_user(&c, "l1", "delivery_review", Some("t1"), "for Bea").unwrap();
        c.execute("UPDATE inbox SET created_ms=0", []).unwrap();
        c.execute("DELETE FROM notifications", []).unwrap();
        escalate(&c, now_ms()).unwrap();
        let sent = pending(&c, now_ms()).unwrap();
        assert_eq!(
            (sent[0].user_id.as_str(), sent[0].ref_id.as_deref()),
            ("a1", Some("t1"))
        );
    }

    #[test]
    fn an_answer_lets_the_next_question_through() {
        let c = routed();
        queue(&c, Some("m1"), "question", Some("t1"), "Which disk?").unwrap();
        let ids: Vec<String> = pending(&c, now_ms()).unwrap().into_iter().map(|o| o.id).collect();
        mark_sent(&c, &ids, now_ms()).unwrap();
        queue(&c, Some("m1"), "question", Some("t1"), "And the size?").unwrap();
        assert!(pending(&c, now_ms()).unwrap().is_empty(), "held within the hour");
        reset_repeats(&c, "question", "t1").unwrap();
        queue(&c, Some("m1"), "question", Some("t1"), "And the size?").unwrap();
        let p = pending(&c, now_ms()).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].message, "And the size?");
        // An unsent one stays, so its hand-over can still settle.
        reset_repeats(&c, "question", "t1").unwrap();
        assert_eq!(pending(&c, now_ms()).unwrap().len(), 1);
    }

    #[test]
    fn only_the_items_the_front_names_are_tried_again() {
        let reply = |status: u16, body: &str| -> anyhow::Result<Response> {
            Ok(Response {
                status: axum::http::StatusCode::from_u16(status).unwrap(),
                content_type: None,
                passed: Vec::new(),
                body: body.to_owned().into(),
            })
        };
        assert_eq!(
            retry_of(&reply(202, "")),
            Some(vec![]),
            "an older front took everything"
        );
        assert_eq!(
            retry_of(&reply(200, r#"{"retry":["n2"]}"#)),
            Some(vec!["n2".to_owned()])
        );
        assert_eq!(retry_of(&reply(200, "{}")), None, "a 200 must name what to retry");
        assert_eq!(retry_of(&reply(500, r#"{"retry":[]}"#)), None);
        assert_eq!(retry_of(&Err(anyhow::anyhow!("front down"))), None);

        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        c.execute(
            "INSERT INTO members(user_id, name, role, created_ms) VALUES('m1', 'Max', 'member', 0)",
            [],
        )
        .unwrap();
        queue(&c, Some("m1"), "task_assigned", Some("t1"), "a").unwrap();
        queue(&c, Some("m1"), "task_assigned", Some("t2"), "b").unwrap();
        let ids: Vec<String> = pending(&c, now_ms()).unwrap().into_iter().map(|o| o.id).collect();
        settle(&c, ids.clone(), Some(vec![ids[1].clone()]), now_ms()).unwrap();
        assert!(pending(&c, now_ms()).unwrap().is_empty(), "the retried one backs off");
        let later: Vec<String> = pending(&c, now_ms() + 60_000)
            .unwrap()
            .into_iter()
            .map(|o| o.id)
            .collect();
        assert_eq!(later, [ids[1].clone()], "the delivered one is never sent again");
        settle(&c, later.clone(), None, now_ms() + 60_000).unwrap();
        let attempts: i64 = c
            .query_row("SELECT attempts FROM notifications WHERE id=?1", [&later[0]], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(attempts, 2, "no answer counts as a failure for the whole batch");
    }

    /// An admin, a member who created task `t1` in General, and a second member.
    fn routed() -> Connection {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        c.execute(
            "INSERT INTO members(user_id, name, role, created_ms) VALUES('a1', 'Ada', 'admin', 0), ('m1', 'Max', 'member', 0), ('l1', 'Lea', 'member', 0)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO tasks(id, title, description, status, created_ms, updated_ms, created_by_kind, created_by_id, department_id)
             VALUES('t1', 't', '', 'open', 0, 0, 'human', 'm1', 'general')",
            [],
        )
        .unwrap();
        c
    }

    fn asked(c: &Connection) -> Vec<String> {
        let mut v: Vec<String> = pending(c, now_ms()).unwrap().into_iter().map(|o| o.user_id).collect();
        v.sort();
        v
    }

    #[test]
    fn approvals_ask_the_lead_and_not_the_admins() {
        let c = routed();
        c.execute("UPDATE departments SET lead_user_id='l1' WHERE id='general'", [])
            .unwrap();
        for kind in APPROVALS {
            queue(&c, None, kind, Some("t1"), "x").unwrap();
        }
        // The lead and the task's creator, three kinds each; no admin.
        assert_eq!(asked(&c), ["l1", "l1", "l1", "m1", "m1", "m1"]);
    }

    #[test]
    fn approvals_without_a_human_lead_ask_the_admins() {
        // No lead at all.
        let c = routed();
        queue(&c, None, "approval", Some("t1"), "x").unwrap();
        assert_eq!(asked(&c), ["a1", "m1"]);
        // An agent leads: agents never decide approvals.
        let c = routed();
        c.execute(
            "UPDATE departments SET lead_agent_id='some-agent' WHERE id='general'",
            [],
        )
        .unwrap();
        queue(&c, None, "plan", Some("t1"), "x").unwrap();
        assert_eq!(asked(&c), ["a1", "m1"]);
        // The lead left the company.
        let c = routed();
        c.execute("UPDATE departments SET lead_user_id='gone' WHERE id='general'", [])
            .unwrap();
        queue(&c, None, "mail", Some("t1"), "x").unwrap();
        assert_eq!(asked(&c), ["a1", "m1"]);
    }

    #[test]
    fn questions_keep_their_recipients() {
        let c = routed();
        c.execute("UPDATE departments SET lead_user_id='l1' WHERE id='general'", [])
            .unwrap();
        queue(&c, None, "question", Some("t1"), "x").unwrap();
        queue(&c, None, "run_failed", Some("t1"), "x").unwrap();
        assert_eq!(asked(&c), ["a1", "a1", "m1"]);
    }

    #[test]
    fn open_approvals_reach_the_admins_after_a_day() {
        let c = routed();
        c.execute("UPDATE departments SET lead_user_id='l1' WHERE id='general'", [])
            .unwrap();
        crate::worker::store::upsert_inbox(&c, "approval", Some("t1"), None, "wants rm").unwrap();
        crate::worker::store::upsert_inbox(&c, "question", Some("t1"), None, "why?").unwrap();
        c.execute("DELETE FROM notifications", []).unwrap();
        let hour = REPEAT_WINDOW_MS;
        let now = now_ms();
        assert_eq!(escalate(&c, now + 23 * hour).unwrap(), 0);
        assert_eq!(
            escalate(&c, now + 25 * hour).unwrap(),
            1,
            "the approval, not the question"
        );
        let sent = pending(&c, now_ms()).unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].user_id.as_str(), sent[0].message.as_str()),
            ("a1", "Open for a day: wants rm")
        );
        assert_eq!(escalate(&c, now + 26 * hour).unwrap(), 0, "once");
        // A decided card is nobody's business any more.
        let c = routed();
        crate::worker::store::upsert_inbox(&c, "plan", Some("t1"), None, "p").unwrap();
        c.execute("UPDATE inbox SET resolved_ms=1", []).unwrap();
        assert_eq!(escalate(&c, now + 25 * hour).unwrap(), 0);
    }
}
