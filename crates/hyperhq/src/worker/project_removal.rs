//! Removing a project for good (archiving is `domain::set_archived`). Every table that refers to a
//! project is listed here: rows without a foreign key would otherwise stay behind unnoticed.

use std::io::ErrorKind;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;

use super::audit::{self, Who};
use super::domain::{self, Wake};
use super::workspace::Layout;
use super::{files, nextcloud};

/// What happens to the project's tasks, documents and routines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Contents {
    Keep,
    Delete,
}

#[derive(Debug)]
pub enum Refused {
    NotFound,
    Busy(String),
    Other(anyhow::Error),
}

impl From<rusqlite::Error> for Refused {
    fn from(e: rusqlite::Error) -> Self {
        Refused::Other(e.into())
    }
}

impl From<anyhow::Error> for Refused {
    fn from(e: anyhow::Error) -> Self {
        Refused::Other(e)
    }
}

/// What the committed removal leaves to do on disk.
#[derive(Debug, Default)]
pub struct Leftovers {
    /// The project's tasks: deleted, or kept without a project.
    pub task_ids: Vec<String>,
    /// Parents elsewhere that no longer wait for any sub-task.
    pub wakes: Vec<Wake>,
}

const TASKS: &str = "(SELECT id FROM tasks WHERE project_id=?1)";

/// Removes the project in one transaction. The audit log, the `runs` rows (cost history), and
/// whatever lies outside HyperHQ's data (repository, folder, Nextcloud) stay.
pub fn remove(c: &mut Connection, id: &str, contents: Contents, who: Who) -> Result<Leftovers, Refused> {
    let tx = c.transaction()?;
    let project = domain::get_project(&tx, id)?.ok_or(Refused::NotFound)?;
    let first_task = |from: &str| -> rusqlite::Result<Option<String>> {
        let sql = format!("SELECT t.title FROM {from} AND t.project_id=?1 LIMIT 1");
        tx.query_row(&sql, [id], |r| r.get(0)).optional()
    };
    // A queued run never started and cost nothing: it waits on with a kept task, and goes with a
    // deleted one (`delete_contents`). The caller holds the scheduler's starts, so none starts now.
    if let Some(title) = first_task("runs r JOIN tasks t ON t.id=r.task_id WHERE r.status='running'")? {
        return Err(Refused::Busy(format!(
            "a run of task \"{title}\" is running: stop it, or wait until it has ended"
        )));
    }
    // Kept tasks keep their gate requests and mails; deleted ones would lose them mid-way.
    if contents == Contents::Delete {
        // Dropping the row would strand the credential in the secret store.
        if let Some(title) = first_task(
            "gate_requests g JOIN tasks t ON t.id=g.task_id WHERE (g.state='pending' OR g.credential_kind IS NOT NULL)",
        )? {
            return Err(Refused::Busy(format!(
                "task \"{title}\" waits for an approval gate or still holds its credential"
            )));
        }
        // Its outcome is written to the mail and the task once the server answers.
        if let Some(title) = first_task("mails m JOIN tasks t ON t.id=m.task_id WHERE m.status='sending'")? {
            return Err(Refused::Busy(format!(
                "a mail of task \"{title}\" is being sent: try again in a minute"
            )));
        }
    }
    // The mappings go first, so no mirror pass reads a removal as something to repeat in Nextcloud.
    nextcloud::set_board(&tx, id, None)?;
    nextcloud::set_folder(&tx, Some(id), None)?;
    let leftovers = match contents {
        Contents::Keep => Leftovers {
            task_ids: keep_contents(&tx, id, &project.name)?,
            wakes: Vec::new(),
        },
        Contents::Delete => delete_contents(&tx, id, who)?,
    };
    for sql in [
        "DELETE FROM project_rights WHERE project_id=?1",
        "DELETE FROM settings WHERE project_id=?1",
        "DELETE FROM budgets WHERE scope='project' AND scope_id=?1",
        "DELETE FROM grants WHERE scope='project' AND scope_id=?1",
        "DELETE FROM note_shares WHERE kind='project' AND target_id=?1",
        "DELETE FROM inbox WHERE kind LIKE 'budget\\_%:project:' || ?1 || ':%' ESCAPE '\\'",
        "DELETE FROM projects WHERE id=?1",
    ] {
        tx.execute(sql, [id])?;
    }
    audit::record(
        &tx,
        who,
        "project.delete",
        id,
        &json!({"name": project.name, "contents": if contents == Contents::Keep { "keep" } else { "delete" }}),
    )?;
    tx.commit()?;
    Ok(leftovers)
}

/// Everything of the project goes; what other tasks had linked to it is cut loose. Children first:
/// most references do not cascade.
fn delete_contents(c: &Connection, id: &str, who: Who) -> Result<Leftovers, Refused> {
    let ids = |sql: &str| -> rusqlite::Result<Vec<String>> { c.prepare(sql)?.query_map([id], |r| r.get(0))?.collect() };
    let task_ids = ids("SELECT id FROM tasks WHERE project_id=?1")?;
    let parents = ids("SELECT DISTINCT p.id FROM tasks t JOIN tasks p ON p.id=t.parent_task_id
         WHERE t.project_id=?1 AND t.status NOT IN ('done','cancelled') AND p.project_id IS NOT ?1")?;
    // For whoever waits on it elsewhere, an unfinished task that goes is as good as cancelled.
    for task in ids("SELECT id FROM tasks WHERE project_id=?1 AND status NOT IN ('done','cancelled')")? {
        for blocked in domain::block_dependents_of_cancelled(c, who, &task)? {
            c.execute(
                "UPDATE inbox SET message='A task this one depends on was deleted with its project. Decide whether to carry on or cancel this task.'
                 WHERE kind='dependency_cancelled' AND task_id=?1 AND resolved_ms IS NULL",
                [blocked],
            )?;
        }
    }
    let runs = format!("(SELECT id FROM runs WHERE task_id IN {TASKS})");
    let docs = "(SELECT id FROM documents WHERE project_id=?1)";
    for sql in [
        format!("DELETE FROM run_events WHERE run_id IN {runs}"),
        format!("DELETE FROM inbox WHERE task_id IN {TASKS} OR run_id IN {runs}"),
        format!("DELETE FROM comments WHERE task_id IN {TASKS}"),
        format!("DELETE FROM notifications WHERE task_id IN {TASKS}"),
        format!("DELETE FROM approvals WHERE task_id IN {TASKS}"),
        format!("DELETE FROM runs WHERE status='queued' AND task_id IN {TASKS}"),
        format!("DELETE FROM plans WHERE task_id IN {TASKS}"),
        format!("DELETE FROM mails WHERE task_id IN {TASKS}"),
        format!("DELETE FROM gate_requests WHERE task_id IN {TASKS}"),
        format!("DELETE FROM task_documents WHERE task_id IN {TASKS} OR document_id IN {docs}"),
        format!("DELETE FROM task_deps WHERE task_id IN {TASKS} OR depends_on IN {TASKS}"),
        format!("UPDATE chats SET task_id=NULL WHERE task_id IN {TASKS}"),
        format!("UPDATE notes SET task_id=NULL WHERE task_id IN {TASKS}"),
        format!("UPDATE proposals SET task_id=NULL WHERE task_id IN {TASKS}"),
        // The run stays as a bare number: budgets and totals must not change.
        format!(
            "UPDATE runs SET task_id=NULL, report=NULL, agent_report=NULL, outcome_detail=NULL,
             token_hash=NULL, session_id=NULL, resumed_from=NULL WHERE task_id IN {TASKS}"
        ),
        format!("UPDATE tasks SET parent_task_id=NULL WHERE parent_task_id IN {TASKS}"),
        "UPDATE tasks SET routine_id=NULL WHERE routine_id IN (SELECT id FROM routines WHERE project_id=?1)".into(),
        // `task_hosts`, `task_runners` and `task_reads` go with their task.
        "DELETE FROM tasks WHERE project_id=?1".into(),
        "DELETE FROM routines WHERE project_id=?1".into(),
        format!("DELETE FROM document_comments WHERE document_id IN {docs}"),
        format!("DELETE FROM document_revisions WHERE document_id IN {docs}"),
        format!("DELETE FROM doc_files WHERE document_id IN {docs}"),
        "DELETE FROM documents WHERE project_id=?1".into(),
    ] {
        c.execute(&sql, [id])?;
    }
    let mut wakes = Vec::new();
    for parent in parents {
        let agent: Option<String> = c
            .query_row(
                "SELECT p.assignee_agent_id FROM tasks p WHERE p.id=?1 AND p.status NOT IN ('done','cancelled')
                   AND p.assignee_agent_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM tasks s
                       WHERE s.parent_task_id=p.id AND s.status NOT IN ('done','cancelled'))",
                [&parent],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(agent_id) = agent {
            wakes.push(Wake {
                agent_id,
                task_id: parent,
                trigger: "children_done",
            });
        }
    }
    Ok(Leftovers { task_ids, wakes })
}

/// The disk half, after the commit. A failure is logged, never an error: the rows are gone.
pub async fn clean_files(layout: &Layout, id: &str, contents: Contents, left: &Leftovers) {
    if contents == Contents::Keep {
        // Tasks without a project look for results under `_none` (this also removes the
        // project's folders once empty). A repository's bare clone stays: working copies of kept
        // tasks borrow its objects.
        for t in &left.task_ids {
            if let Err(e) = layout.move_kept_results(t, Some(id), None).await {
                tracing::warn!("keeping results of project {id}: {e:#}");
            }
        }
        return;
    }
    // Only what the deleted tasks own: a task moved out of the project may have results here too.
    for t in &left.task_ids {
        for dir in [
            layout.task_dir(t),
            files::dir(layout, t),
            layout.company_dir.join("staging").join(t),
            layout.company_dir.join("sessions").join(t),
            layout.project_results(id).join(t),
            layout.project_results("_none").join(t),
        ] {
            remove_tree(&dir).await;
        }
    }
    // These two fail, and so stay, while something is still in them.
    let _ = tokio::fs::remove_dir(layout.project_results(id)).await;
    let _ = tokio::fs::remove_dir(layout.company_dir.join("projects").join(id)).await;
    // After the deleted tasks' folders: their own clones must not count.
    if !objects_borrowed(layout, id).await {
        remove_tree(&layout.company_dir.join("repos").join(format!("{id}.git"))).await;
    }
}

/// Never follows links: the project folder a task links to stays as it is.
async fn remove_tree(dir: &Path) {
    match tokio::fs::remove_dir_all(dir).await {
        Err(e) if e.kind() != ErrorKind::NotFound => tracing::warn!("removing {}: {e}", dir.display()),
        _ => {}
    }
}

/// Whether a task's clone still borrows the objects of this project's bare clone (a task moved out
/// of the project keeps its clone). In doubt: yes.
// shortcut: looks into every task folder on each delete; record borrowers in the database if that
// gets slow.
async fn objects_borrowed(layout: &Layout, project: &str) -> bool {
    let wanted = format!("/repos/{project}.git/objects");
    let mut tasks = match tokio::fs::read_dir(layout.company_dir.join("tasks")).await {
        Ok(tasks) => tasks,
        Err(e) => return e.kind() != ErrorKind::NotFound,
    };
    loop {
        let task = match tasks.next_entry().await {
            Ok(Some(task)) => task,
            Ok(None) => return false,
            Err(_) => return true,
        };
        let file = task.path().join("repo/.git/objects/info/alternates");
        // The agent owns this file: never open a link, a pipe or anything huge.
        match tokio::fs::symlink_metadata(&file).await {
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Ok(m) if m.is_file() && m.len() < 4096 => match tokio::fs::read_to_string(&file).await {
                Ok(text) if !text.contains(&wanted) => {}
                _ => return true,
            },
            _ => return true,
        }
    }
}

/// Tasks, documents and routines go on without a project. Returns the tasks.
fn keep_contents(c: &Connection, id: &str, name: &str) -> Result<Vec<String>, Refused> {
    let tasks = c
        .prepare("SELECT id FROM tasks WHERE project_id=?1")?
        .query_map([id], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let docs: Vec<(String, String)> = c
        .prepare("SELECT id, title FROM documents WHERE project_id=?1")?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (doc, title) in docs {
        let mut free = title.clone();
        let mut n = 1;
        while c
            .query_row(
                "SELECT 1 FROM documents WHERE project_id IS NULL AND title=?1",
                [&free],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
        {
            free = match n {
                1 => format!("{title} ({name})"),
                _ => format!("{title} ({name}) {n}"),
            };
            n += 1;
        }
        // Forgetting the file makes the mirror write it again where the page lives now.
        c.execute("DELETE FROM doc_files WHERE document_id=?1", [&doc])?;
        c.execute(
            "UPDATE documents SET project_id=NULL, title=?2 WHERE id=?1",
            params![doc, free],
        )?;
    }
    // Not an edit of the task: `updated_ms` stays, or every old task would count as fresh
    // (dashboard, board order, folder cleanup).
    c.execute("UPDATE tasks SET project_id=NULL WHERE project_id=?1", [id])?;
    c.execute(
        "UPDATE routines SET project_id=NULL, enabled=0 WHERE project_id=?1",
        [id],
    )?;
    Ok(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    const ADMIN: Who<'static> = Who { kind: "human", id: "u" };

    /// Project `p` ("infra") with a row in every table that refers to it or to its task `t1`, and
    /// a task `o` without a project that hangs on both.
    fn seeded() -> Connection {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        c.execute_batch(
            "INSERT INTO agents(id,name,model,effort,prompt,config,created_ms,department_id) VALUES('a','a','m','low','','{}',0,'general');
             INSERT INTO projects(id,name,created_ms,department_id) VALUES('p','infra',0,'general');
             INSERT INTO project_rights VALUES('m','p','read');
             INSERT INTO settings(key,project_id,value) VALUES('documents','p','on');
             INSERT INTO budgets VALUES('project','p',100);
             INSERT INTO grants VALUES('project','p','connector','K');
             INSERT INTO routines(id,name,task_title,project_id,enabled,created_ms,department_id) VALUES('r1','r','x','p',1,0,'general');
             INSERT INTO tasks(id,title,description,status,created_ms,updated_ms,department_id,project_id,routine_id) VALUES('t1','Zebra plan','','open',0,0,'general','p','r1');
             INSERT INTO tasks(id,title,description,status,created_ms,updated_ms,department_id,parent_task_id,routine_id) VALUES('o','other','','open',0,0,'general','t1','r1');
             INSERT INTO task_deps VALUES('o','t1');
             INSERT INTO comments(id,task_id,author_kind,body,created_ms) VALUES('c1','t1','human','zebra comment',0);
             INSERT INTO runs(id,agent_id,task_id,kind,trigger,status,not_before_ms,created_ms,ended_ms,tokens,cost_usd,department_id,report) VALUES('run1','a','t1','task','assignment','finished',0,0,5,40,0.5,'general','secret');
             INSERT INTO run_events VALUES('run1',1,0,'{}');
             INSERT INTO inbox(id,kind,task_id,message,created_ms,updated_ms) VALUES('i1','question','t1','?',0,0);
             INSERT INTO inbox(id,kind,run_id,message,created_ms,updated_ms) VALUES('i2','run_failed','run1','!',0,0);
             INSERT INTO inbox(id,kind,message,created_ms,updated_ms) VALUES('i3','budget_exhausted:project:p:2026-01','!',0,0);
             INSERT INTO notifications(id,user_id,kind,task_id,message,created_ms) VALUES('n1','u','question','t1','?',0);
             INSERT INTO approvals(id,task_id,agent_id,key,tool_name,input,status,created_ms) VALUES('ap','t1','a','k','Bash','{}','pending',0);
             INSERT INTO proposals(id,agent_id,body,reason,task_id,status,created_ms) VALUES('pr','a','b','r','t1','pending',0);
             INSERT INTO plans(id,task_id,agent_id,summary,steps,created_ms) VALUES('pl','t1','a','s','[]',0);
             INSERT INTO mails(id,task_id,agent_id,recipients,subject,body,created_ms) VALUES('ml','t1','a','x','s','b',0);
             INSERT INTO gate_requests(id,gate,gate_id,task_id,agent_id,action,detail,state,created_ms) VALUES('g1','g','1','t1','a','x','{}','denied',0);
             INSERT INTO chats(id,agent_id,created_by,task_id,created_ms,updated_ms) VALUES('ch','a','u','t1',0,0);
             INSERT INTO notes(id,author_id,body,task_id,created_ms,updated_ms) VALUES('no','u','n','t1',0,0);
             INSERT INTO note_shares VALUES('no','project','p');
             INSERT INTO documents(id,project_id,title,body,revision,created_ms,updated_ms) VALUES('dc',NULL,'Runbook','company',1,0,0);
             INSERT INTO documents(id,project_id,title,body,revision,created_ms,updated_ms) VALUES('d1','p','Runbook','zebra doc',1,0,0);
             INSERT INTO document_revisions(document_id,revision,title,body,author_kind,created_ms) VALUES('d1',1,'Runbook','zebra doc','human',0);
             INSERT INTO document_comments(id,document_id,revision,quote,body,author_kind,created_ms) VALUES('dm','d1',1,'q','b','human',0);
             INSERT INTO task_documents VALUES('o','d1');
             INSERT INTO task_documents VALUES('t1','dc');
             INSERT INTO hosts(name,config,updated_ms) VALUES('h','{}',0);
             INSERT INTO task_hosts VALUES('t1','l','h');
             INSERT INTO task_runners VALUES('t1','mac');
             INSERT INTO deck_boards VALUES('p',1,'{}');
             INSERT INTO deck_cards(task_id,board_id,card_id,stack_id,card_modified,task_updated_ms) VALUES('t1',1,2,3,0,0);
             INSERT INTO nextcloud_folders VALUES('p','Docs/infra');
             INSERT INTO doc_files VALUES('d1','Docs/infra/Runbook.md','e',1);",
        )
        .unwrap();
        c
    }

    fn count(c: &Connection, table: &str, whre: &str) -> i64 {
        c.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE {whre}"), [], |r| r.get(0))
            .unwrap()
    }

    /// No row is left that names the project, and no foreign key dangles.
    fn gone(c: &Connection) {
        for (table, whre) in [
            ("projects", "id='p'"),
            ("project_rights", "project_id='p'"),
            ("settings", "project_id='p'"),
            ("budgets", "scope_id='p'"),
            ("grants", "scope_id='p'"),
            ("note_shares", "target_id='p'"),
            ("deck_boards", "project_id='p'"),
            ("deck_cards", "task_id='t1'"),
            ("nextcloud_folders", "project_id='p'"),
            ("tasks", "project_id='p'"),
            ("documents", "project_id='p'"),
            ("routines", "project_id='p'"),
            ("inbox", "kind LIKE 'budget_%:project:p:%'"),
        ] {
            assert_eq!(count(c, table, whre), 0, "{table} {whre}");
        }
        assert_eq!(count(c, "pragma_foreign_key_check", "1"), 0);
    }

    fn totals(c: &Connection) -> (i64, f64, i64) {
        c.query_row(
            "SELECT SUM(tokens), SUM(cost_usd), COUNT(*) FROM runs WHERE department_id='general'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    }

    #[test]
    fn keeping_contents_moves_them_to_the_company() {
        let mut c = seeded();
        let before = totals(&c);
        remove(&mut c, "p", Contents::Keep, ADMIN).unwrap();
        gone(&c);
        assert_eq!(totals(&c), before);
        assert_eq!(count(&c, "tasks", "project_id IS NULL"), 2);
        assert_eq!(count(&c, "comments", "1"), 1);
        assert_eq!(count(&c, "routines", "id='r1' AND project_id IS NULL AND enabled=0"), 1);
        assert_eq!(count(&c, "documents", "id='d1' AND title='Runbook (infra)'"), 1);
        assert_eq!(count(&c, "documents", "id='dc' AND title='Runbook'"), 1);
        assert_eq!(count(&c, "doc_files", "1"), 0, "mirrored again where it lives now");
        assert_eq!(count(&c, "audit", "action='project.delete' AND target='p'"), 1);
    }

    #[test]
    fn a_taken_title_gets_a_number() {
        let mut c = seeded();
        c.execute(
            "INSERT INTO documents(id,title,body,revision,created_ms,updated_ms) VALUES('dx','Runbook (infra)','',1,0,0)",
            [],
        )
        .unwrap();
        remove(&mut c, "p", Contents::Keep, ADMIN).unwrap();
        assert_eq!(count(&c, "documents", "id='d1' AND title='Runbook (infra) 2'"), 1);
    }

    #[test]
    fn deleting_everything_leaves_only_bare_runs() {
        let mut c = seeded();
        // A sub-task inside the project: the order of the deletes must not matter.
        c.execute(
            "INSERT INTO tasks(id,title,description,status,created_ms,updated_ms,department_id,project_id,parent_task_id) VALUES('t2','Zebra sub','','done',0,0,'general','p','t1')",
            [],
        )
        .unwrap();
        let before = totals(&c);
        let mut left = remove(&mut c, "p", Contents::Delete, ADMIN).unwrap().task_ids;
        left.sort();
        assert_eq!(left, ["t1", "t2"]);
        gone(&c);
        assert_eq!(totals(&c), before);
        for table in [
            "comments",
            "run_events",
            "notifications",
            "approvals",
            "plans",
            "mails",
            "gate_requests",
            "deck_cards",
            "task_documents",
            "task_deps",
            "task_hosts",
            "task_runners",
            "document_revisions",
            "document_comments",
            "doc_files",
            "routines",
        ] {
            assert_eq!(count(&c, table, "1"), 0, "{table}");
        }
        assert_eq!(count(&c, "tasks", "1"), 1, "only the other project's task is left");
        assert_eq!(count(&c, "tasks", "id='o' AND status='blocked'"), 1);
        assert_eq!(count(&c, "inbox", "1"), 1);
        assert_eq!(count(&c, "inbox", "task_id='o' AND message LIKE '%was deleted%'"), 1);
        assert_eq!(
            count(&c, "tasks", "id='o' AND parent_task_id IS NULL AND routine_id IS NULL"),
            1
        );
        assert_eq!(count(&c, "documents", "1"), 1);
        assert_eq!(count(&c, "chats", "task_id IS NULL"), 1);
        assert_eq!(count(&c, "notes", "task_id IS NULL"), 1);
        assert_eq!(count(&c, "proposals", "task_id IS NULL"), 1);
        assert_eq!(
            count(
                &c,
                "runs",
                "id='run1' AND task_id IS NULL AND report IS NULL AND tokens=40 AND cost_usd=0.5"
            ),
            1
        );
        assert_eq!(count(&c, "search", "search MATCH 'zebra'"), 0);
    }

    #[test]
    fn deleting_everything_wakes_a_parent_outside_the_project() {
        for (child, woken) in [("open", 1), ("done", 0)] {
            let mut c = seeded();
            c.execute_batch(&format!(
                "INSERT INTO tasks(id,title,description,status,assignee_agent_id,created_ms,updated_ms,department_id) VALUES('par','parent','','in_progress','a',0,0,'general');
                 INSERT INTO tasks(id,title,description,status,created_ms,updated_ms,department_id,project_id,parent_task_id) VALUES('t3','child','','{child}',0,0,'general','p','par');"
            ))
            .unwrap();
            let wakes = remove(&mut c, "p", Contents::Delete, ADMIN).unwrap().wakes;
            assert_eq!(wakes.len(), woken, "child {child}");
            assert!(
                wakes
                    .iter()
                    .all(|w| w.agent_id == "a" && w.task_id == "par" && w.trigger == "children_done")
            );
        }
    }

    /// A queued run (say of a paused agent) waits on with its kept task, and goes with a deleted one.
    #[test]
    fn a_queued_run_does_not_hold_the_project() {
        let queued = "INSERT INTO runs(id,agent_id,task_id,kind,trigger,status,not_before_ms,created_ms) VALUES('run2','a','t1','task','comment','queued',0,1)";
        let mut c = seeded();
        c.execute(queued, []).unwrap();
        remove(&mut c, "p", Contents::Keep, ADMIN).unwrap();
        assert_eq!(count(&c, "runs", "id='run2' AND status='queued' AND task_id='t1'"), 1);

        let mut c = seeded();
        c.execute(queued, []).unwrap();
        let before = totals(&c);
        remove(&mut c, "p", Contents::Delete, ADMIN).unwrap();
        assert_eq!(count(&c, "runs", "id='run2'"), 0);
        assert_eq!(count(&c, "runs", "id='run1'"), 1, "the finished run stays as a number");
        assert_eq!((totals(&c).0, totals(&c).1), (before.0, before.1));
        assert_eq!(count(&c, "pragma_foreign_key_check", "1"), 0);
    }

    #[test]
    fn a_busy_project_is_not_removed() {
        for (busy, modes) in [
            (
                "UPDATE runs SET status='running'",
                &[Contents::Keep, Contents::Delete][..],
            ),
            ("UPDATE gate_requests SET state='pending'", &[Contents::Delete][..]),
            (
                "UPDATE gate_requests SET credential_kind='token'",
                &[Contents::Delete][..],
            ),
            ("UPDATE mails SET status='sending'", &[Contents::Delete][..]),
        ] {
            let mut c = seeded();
            c.execute(busy, []).unwrap();
            for &contents in modes {
                let e = remove(&mut c, "p", contents, ADMIN).err();
                let Some(Refused::Busy(why)) = e else {
                    panic!("{busy}: {e:?}");
                };
                assert!(why.contains("\"Zebra plan\""), "names the task: {why}");
            }
            assert_eq!(count(&c, "projects", "id='p'"), 1);
            assert_eq!(count(&c, "tasks", "project_id='p'"), 1);
        }
    }

    /// Kept tasks keep their gate requests and mails, so these hold back only deleting everything.
    #[test]
    fn keeping_contents_does_not_wait_for_gates_or_mails() {
        let mut c = seeded();
        c.execute_batch(
            "UPDATE gate_requests SET state='pending', credential_kind='token'; UPDATE mails SET status='sending';",
        )
        .unwrap();
        let kept = remove(&mut c, "p", Contents::Keep, ADMIN).unwrap().task_ids;
        assert_eq!(kept, ["t1"]);
        assert_eq!(count(&c, "gate_requests", "task_id='t1' AND state='pending'"), 1);
        assert_eq!(count(&c, "mails", "task_id='t1' AND status='sending'"), 1);
        assert_eq!(
            count(&c, "tasks", "id='t1' AND updated_ms=0"),
            1,
            "not counted as an edit"
        );
    }

    #[test]
    fn an_unknown_project_is_not_found() {
        let mut c = seeded();
        let e = remove(&mut c, "nope", Contents::Keep, ADMIN).err();
        assert!(matches!(e, Some(Refused::NotFound)), "{e:?}");
    }
}
