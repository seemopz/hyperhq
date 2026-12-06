//! Session resume (spec §6.4). A task run continues the agent's last successful session on the same
//! task, like a conversation that goes on; `session: fresh` in AGENT.md turns it off. It starts
//! fresh, with the full briefing, when there is no session, the AGENT.md changed since the session
//! began, the session already failed to resume once, or (sandbox) its transcript was not kept. A
//! resumed run that fails is recorded as a resume failure (not a run failure) and a fresh run for
//! the same wake is queued at once.
//!
//! The CLI keeps its transcripts in its config dir. In the sandbox that dir is private to the run
//! and removed with it, so the worker keeps a copy per agent and task in `sessions/<task>/<agent>`,
//! a folder no run can reach, and puts it back before the next run resumes.

use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};

/// The outcome recorded for a run whose resume failed.
pub const FAILED_OUTCOME: &str = "resume_failed";

/// A kept transcript larger than this is dropped: the next run starts fresh instead of reading
/// an enormous history again.
pub const MAX_SESSION_BYTES: u64 = 256 * 1024 * 1024;

/// The session a run continues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    /// When the run that left it started: comments from then on are new to the session.
    pub since_ms: i64,
}

/// The session to resume for this agent on this task, if any.
pub fn session_to_resume(
    c: &Connection,
    mode: Option<&str>,
    agent: &str,
    task: &str,
) -> anyhow::Result<Option<Session>> {
    if mode == Some("fresh") {
        return Ok(None);
    }
    let last: Option<(String, i64)> = c
        .query_row(
            "SELECT session_id, COALESCE(started_ms, created_ms) FROM runs
             WHERE agent_id=?1 AND task_id=?2 AND kind='task' AND status='finished' AND outcome='success'
               AND session_id IS NOT NULL
             ORDER BY ended_ms DESC LIMIT 1",
            params![agent, task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, since_ms)) = last else {
        return Ok(None);
    };
    // A session that failed to resume once is not tried again: the fresh run that followed starts
    // the next one.
    let failed: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE agent_id=?1 AND task_id=?2 AND outcome=?3 AND resumed_from=?4)",
        params![agent, task, FAILED_OUTCOME, id],
        |r| r.get(0),
    )?;
    // A changed AGENT.md (prompt, model, rights) starts a new session, so old turns do not
    // contradict the new instructions.
    let changed: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_revisions WHERE agent_id=?1 AND ts_ms>?2)",
        params![agent, since_ms],
        |r| r.get(0),
    )?;
    Ok((!failed && !changed).then_some(Session { id, since_ms }))
}

/// After a resumed run failed: record it as a resume failure (not a run failure) and queue a fresh
/// run for the same wake (same trigger, so a mention or review keeps its rights). Returns true if it
/// handled the outcome.
pub fn fall_back(
    c: &Connection,
    run_id: &str,
    agent: &str,
    task: &str,
    trigger: &str,
    attempt: i64,
) -> anyhow::Result<bool> {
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
    crate::worker::store::enqueue_run(c, agent, task, trigger, attempt, crate::db::now_ms())?;
    Ok(true)
}

/// `<company>/sessions/<task>/<agent>`: where the worker keeps an agent's transcripts of a task.
pub fn store_dir(company_dir: &Path, task: &str, agent: &str) -> PathBuf {
    company_dir.join("sessions").join(task).join(agent)
}

/// Removes the kept transcripts of a task (its folder is cleaned up, or the task deleted).
pub fn forget_task(company_dir: &Path, task: &str) -> std::io::Result<()> {
    match fs::remove_dir_all(company_dir.join("sessions").join(task)) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Whether `dir` (a [`store_dir`]) holds the transcript of `session`.
pub fn stored(dir: &Path, session: &str) -> bool {
    let name = format!("{session}.jsonl");
    let Ok(projects) = fs::read_dir(dir.join("projects")) else {
        return false;
    };
    projects
        .flatten()
        .any(|p| fs::symlink_metadata(p.path().join(&name)).is_ok_and(|m| m.is_file()))
}

/// Keeps the transcripts of a finished run: its CLI config dir's `projects/` replaces what `dir`
/// held. Only folders and regular files are copied, never links (the agent could plant one). Over
/// [`MAX_SESSION_BYTES`] nothing is kept, and the next run starts fresh.
pub fn save(config_dir: &Path, dir: &Path) -> anyhow::Result<()> {
    let parent = dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("no parent of {}", dir.display()))?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
    let tmp = dir.with_extension("new");
    remove(&tmp)?;
    let mut budget = MAX_SESSION_BYTES;
    let from = config_dir.join("projects");
    let copied = if fs::symlink_metadata(&from).is_ok_and(|m| m.is_dir()) {
        copy_tree(&from, &tmp.join("projects"), &mut budget)
    } else {
        Ok(false)
    };
    let fits = match copied {
        Ok(fits) => fits,
        Err(e) => {
            let _ = remove(&tmp);
            return Err(e);
        }
    };
    remove(dir)?;
    if fits {
        fs::rename(&tmp, dir)?;
    } else {
        remove(&tmp)?;
    }
    Ok(())
}

/// Puts the kept transcripts into a new run's CLI config dir, before the CLI starts.
pub fn restore(dir: &Path, config_dir: &Path) -> anyhow::Result<()> {
    let mut budget = u64::MAX;
    copy_tree(&dir.join("projects"), &config_dir.join("projects"), &mut budget)?;
    Ok(())
}

fn remove(p: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(p) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Copies folders and regular files below `from` (links and others are skipped, files opened with
/// `O_NOFOLLOW`). Returns false as soon as more than `budget` bytes would be copied.
fn copy_tree(from: &Path, to: &Path, budget: &mut u64) -> anyhow::Result<bool> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            if !copy_tree(&entry.path(), &target, budget)? {
                return Ok(false);
            }
        } else if kind.is_file() {
            let mut src = fs::OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NOFOLLOW)
                .open(entry.path())?;
            let len = src.metadata()?.len();
            if len > *budget {
                return Ok(false);
            }
            *budget -= len;
            let mut dst = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&target)?;
            std::io::copy(&mut src, &mut dst)?;
            dst.flush()?;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};
    use crate::worker::{agents, audit::Who, store};

    fn setup(md: &str) -> (Connection, String, String) {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let doc = agents::parse(md).unwrap();
        let a = agents::save(&c, None, &doc, Who::SYSTEM).unwrap().id;
        // The revision is older than every run below.
        c.execute("UPDATE agent_revisions SET ts_ms=0", []).unwrap();
        let t = store::insert_simple_task(&c, "t", "d", Some(&a)).unwrap().id;
        (c, a, t)
    }

    fn finished(c: &Connection, a: &str, t: &str, outcome: &str, session: &str, at: i64) -> String {
        let id = store::enqueue_run(c, a, t, "x", 1, 0).unwrap().unwrap();
        store::mark_running(c, &id).unwrap();
        c.execute(
            "UPDATE runs SET status='finished', outcome=?2, session_id=?3, started_ms=?4, ended_ms=?4 WHERE id=?1",
            params![id, outcome, session, at],
        )
        .unwrap();
        id
    }

    #[test]
    fn only_a_successful_run_is_resumed_and_resume_is_the_default() {
        let (c, a, t) = setup("---\nname: a\nmodel: m\n---\n");
        assert_eq!(session_to_resume(&c, None, &a, &t).unwrap(), None, "nothing yet");
        finished(&c, &a, &t, "success", "good", 1);
        // A later failed run (e.g. a broken resume) must not become the session to resume.
        finished(&c, &a, &t, "error", "broken", 2);
        let s = session_to_resume(&c, None, &a, &t).unwrap();
        assert_eq!(
            s,
            Some(Session {
                id: "good".into(),
                since_ms: 1
            })
        );
        assert_eq!(session_to_resume(&c, Some("resume"), &a, &t).unwrap(), s);
        assert_eq!(session_to_resume(&c, Some("fresh"), &a, &t).unwrap(), None);
    }

    #[test]
    fn a_session_that_failed_to_resume_is_not_tried_again() {
        let (c, a, t) = setup("---\nname: a\nmodel: m\n---\n");
        finished(&c, &a, &t, "success", "s1", 1);
        let r = finished(&c, &a, &t, "error", "s1", 2);
        c.execute("UPDATE runs SET resumed_from='s1' WHERE id=?1", [&r])
            .unwrap();
        assert!(fall_back(&c, &r, &a, &t, "comment", 1).unwrap());
        let (outcome,): (String,) = c
            .query_row("SELECT outcome FROM runs WHERE id=?1", [&r], |r| Ok((r.get(0)?,)))
            .unwrap();
        assert_eq!(outcome, FAILED_OUTCOME);
        let trigger: String = c
            .query_row("SELECT trigger FROM runs WHERE status='queued'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(trigger, "comment", "the fresh run answers the same wake");
        c.execute("DELETE FROM runs WHERE status='queued'", []).unwrap();
        assert_eq!(session_to_resume(&c, None, &a, &t).unwrap(), None);
        // The fresh run's session is resumed again.
        finished(&c, &a, &t, "success", "s2", 3);
        assert_eq!(
            session_to_resume(&c, None, &a, &t).unwrap().map(|s| s.id).as_deref(),
            Some("s2")
        );
    }

    #[test]
    fn a_changed_agent_starts_fresh() {
        let (c, a, t) = setup("---\nname: a\nmodel: m\n---\n");
        finished(&c, &a, &t, "success", "s1", 5);
        c.execute("UPDATE agent_revisions SET ts_ms=6", []).unwrap();
        assert_eq!(session_to_resume(&c, None, &a, &t).unwrap(), None);
    }

    #[test]
    fn transcripts_are_kept_without_links_and_put_back() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("claude-config");
        let project = cfg.join("projects/-tasks-t1-repo");
        fs::create_dir_all(project.join("s1/subagents")).unwrap();
        fs::write(project.join("s1.jsonl"), "{}\n").unwrap();
        fs::write(project.join("s1/subagents/x.jsonl"), "{}\n").unwrap();
        let secret = tmp.path().join("secret");
        fs::write(&secret, "token").unwrap();
        std::os::unix::fs::symlink(&secret, project.join("planted.jsonl")).unwrap();
        let store = store_dir(&tmp.path().join("company"), "t1", "a1");
        save(&cfg, &store).unwrap();
        assert!(stored(&store, "s1"));
        assert!(!stored(&store, "s2"));
        assert!(
            !store.join("projects/-tasks-t1-repo/planted.jsonl").exists(),
            "links are never copied"
        );

        // A new run's config dir gets them back.
        let next = tmp.path().join("next-config");
        fs::create_dir_all(&next).unwrap();
        restore(&store, &next).unwrap();
        assert!(next.join("projects/-tasks-t1-repo/s1.jsonl").is_file());
        assert!(next.join("projects/-tasks-t1-repo/s1/subagents/x.jsonl").is_file());

        // The next save replaces the old copy; a run without transcripts leaves none.
        let empty = tmp.path().join("empty-config");
        fs::create_dir_all(&empty).unwrap();
        save(&empty, &store).unwrap();
        assert!(!stored(&store, "s1"));
        forget_task(&tmp.path().join("company"), "t1").unwrap();
        assert!(!tmp.path().join("company/sessions/t1").exists());
        forget_task(&tmp.path().join("company"), "t1").unwrap();
    }
}
