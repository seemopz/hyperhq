//! Commands an agent on a remote runner asks to run as root (mac remote runner design
//! 2026-11-20, slice S5). A person allows one, the root helper in the VM fetches it and runs it
//! once, and the agent's `request_sudo` call returns its output.

use rusqlite::{Connection, params};

use super::store;
use crate::db::now_ms;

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
