//! Optional session resume (spec §6.4). Default is a fresh run with a briefing. With
//! `session: resume` in AGENT.md a run continues the agent's last session on the same task, and any
//! resume failure falls back to a fresh run at once, without counting as a failure.
//!
//! Everything about resuming lives here and in the `session` field, so it can be removed without
//! a trace: delete this module, the field and the calls marked `resume::`.

use rusqlite::{Connection, OptionalExtension, params};

/// The trigger of the fresh run queued after a failed resume.
pub const FALLBACK_TRIGGER: &str = "resume_fallback";
/// The outcome recorded for a run whose resume failed.
pub const FAILED_OUTCOME: &str = "resume_failed";

/// The session to resume for this run, if the agent wants it and a successful run left one.
pub fn session_to_resume(
    c: &Connection,
    mode: Option<&str>,
    agent: &str,
    task: &str,
    trigger: &str,
) -> anyhow::Result<Option<String>> {
    if mode != Some("resume") || trigger == FALLBACK_TRIGGER {
        return Ok(None);
    }
    Ok(c.query_row(
        "SELECT session_id FROM runs WHERE agent_id=?1 AND task_id=?2 AND status='finished' AND outcome='success'
           AND session_id IS NOT NULL
         ORDER BY ended_ms DESC LIMIT 1",
        params![agent, task],
        |r| r.get(0),
    )
    .optional()?)
}

/// After a resumed run failed: record it as a resume failure (not a run failure) and queue a fresh
/// run. Returns true if it handled the outcome.
pub fn fall_back(c: &Connection, run_id: &str, agent: &str, task: &str, attempt: i64) -> anyhow::Result<bool> {
    let resumed: Option<String> = c
        .query_row("SELECT resumed_from FROM runs WHERE id=?1", [run_id], |r| r.get(0))
        .optional()?
        .flatten();
    if resumed.is_none() {
        return Ok(false);
    }
    c.execute(
        "UPDATE runs SET outcome=?2 WHERE id=?1",
        params![run_id, FAILED_OUTCOME],
    )?;
    crate::worker::store::enqueue_run(c, agent, task, FALLBACK_TRIGGER, attempt, crate::db::now_ms())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};
    use crate::worker::{agents, audit::Who, store};

    #[test]
    fn only_a_successful_run_is_resumed() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let doc = agents::parse("---\nname: a\nmodel: m\nsession: resume\n---\n").unwrap();
        let a = agents::save(&c, None, &doc, Who::SYSTEM).unwrap().id;
        let t = store::insert_simple_task(&c, "t", "d", Some(&a)).unwrap().id;
        let finished = |outcome: &str, session: &str, ended: i64| {
            let id = store::enqueue_run(&c, &a, &t, "x", 1, 0).unwrap().unwrap();
            store::mark_running(&c, &id).unwrap();
            c.execute(
                "UPDATE runs SET status='finished', outcome=?2, session_id=?3, ended_ms=?4 WHERE id=?1",
                params![id, outcome, session, ended],
            )
            .unwrap();
        };
        finished("success", "good", 1);
        // A later failed run (e.g. a broken resume) must not become the session to resume.
        finished("error", "broken", 2);
        let s = session_to_resume(&c, Some("resume"), &a, &t, "comment").unwrap();
        assert_eq!(s.as_deref(), Some("good"));
        assert_eq!(
            session_to_resume(&c, Some("resume"), &a, &t, FALLBACK_TRIGGER).unwrap(),
            None
        );
    }
}
