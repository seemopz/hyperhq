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

/// The session to resume for this run, if the agent wants it and one exists.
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
        "SELECT session_id FROM runs WHERE agent_id=?1 AND task_id=?2 AND status='finished' AND session_id IS NOT NULL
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
