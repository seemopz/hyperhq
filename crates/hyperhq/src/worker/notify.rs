//! The notification outbox (spec §12). Inbox items for a person, and shared ones for the company's
//! admins, become outbox rows in the same transaction; a loop hands them to the front, which
//! sends them on each person's channels. Repeats of the same (person, kind, task) within an hour
//! are not sent again; the inbox count still rises.

use std::time::Duration;

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::db::{Db, new_id, now_ms};
use crate::uds::{Client, Response};

const REPEAT_WINDOW_MS: i64 = 60 * 60 * 1000;
const BATCH: i64 = 50;
/// After this many failed hand-overs a message is dropped (the inbox item stays).
const MAX_ATTEMPTS: i64 = 20;

/// Queues a message for `user`, or, when the item is shared, for every company admin and, if it
/// asks for a decision (a question, approval, plan, mail, agent change), for the person who
/// created its task. Run failures and sync conflicts are the admins' to handle.
pub fn queue(c: &Connection, user: Option<&str>, kind: &str, task: Option<&str>, message: &str) -> anyhow::Result<()> {
    let recipients: Vec<String> = match user {
        Some(u) => vec![u.to_owned()],
        None => c
            .prepare(
                "SELECT user_id FROM members WHERE role='admin'
                 UNION
                 SELECT m.user_id FROM tasks t JOIN members m ON m.user_id=t.created_by_id
                 WHERE t.id=?1 AND t.created_by_kind='human'
                   AND ?2 IN ('question', 'approval', 'plan', 'mail', 'agent_change')",
            )?
            .query_map(params![task, kind], |r| r.get(0))?
            .collect::<Result<_, _>>()?,
    };
    let now = now_ms();
    for u in recipients {
        let recent: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM notifications WHERE user_id=?1 AND kind=?2 AND task_id IS ?3 AND created_ms>?4)",
            params![u, kind, task, now - REPEAT_WINDOW_MS],
            |r| r.get(0),
        )?;
        if !recent {
            c.execute(
                "INSERT INTO notifications(id, user_id, kind, task_id, message, created_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![new_id(), u, kind, task, message, now],
            )?;
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct Outgoing {
    pub id: String,
    pub user_id: String,
    pub kind: String,
    pub task_id: Option<String>,
    pub message: String,
}

pub fn pending(c: &Connection, now: i64) -> anyhow::Result<Vec<Outgoing>> {
    let mut q = c.prepare(
        "SELECT id, user_id, kind, task_id, message FROM notifications
         WHERE sent_ms IS NULL AND next_ms<=?1 ORDER BY created_ms LIMIT ?2",
    )?;
    Ok(q.query_map(params![now, BATCH], |r| {
        Ok(Outgoing {
            id: r.get(0)?,
            user_id: r.get(1)?,
            kind: r.get(2)?,
            task_id: r.get(3)?,
            message: r.get(4)?,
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
            "INSERT INTO tasks(id, title, description, status, priority, created_ms, updated_ms, created_by_kind, created_by_id)
             VALUES('t9', 't', '', 'open', 'normal', 0, 0, 'human', 'm1')",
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
}
