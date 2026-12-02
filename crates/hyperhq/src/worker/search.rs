//! Company-wide full-text search over task titles and descriptions, comments, documents and result
//! file names: the FTS5 table `search` (migration 029). Triggers keep tasks, comments and documents
//! in sync; result names are written here when a run ends (`index_results`).

use rusqlite::{Connection, params};
use serde::Serialize;

use super::authz::Object;

/// Hits shown per kind.
pub const PER_KIND: usize = 5;
/// Rows read per kind before the rights filter.
const SCAN: i64 = 50;
/// Where a snippet's match starts and ends; the UI highlights between them.
pub const MARK: (&str, &str) = ("\u{2}", "\u{3}");

#[derive(Debug, Default, Serialize)]
pub struct Hits {
    pub tasks: Vec<Hit>,
    pub comments: Vec<Hit>,
    pub documents: Vec<Hit>,
    pub results: Vec<Hit>,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    /// The task, comment or document id; for a result, its path below `results/`.
    pub id: String,
    /// The task it hangs on (none for documents).
    pub task_id: Option<String>,
    /// The task's or document's title.
    pub title: String,
    /// The task's status (none for documents).
    pub status: Option<String>,
    /// Text around the match, the match between `MARK`s.
    pub snippet: String,
}

/// The user's words as an FTS5 query: every word must appear, each as a word prefix. Quoting each
/// word keeps FTS5 syntax (`NOT`, `:`, `"`, `*`) out of the user's hands.
fn fts_query(q: &str) -> Option<String> {
    let words: Vec<String> = q
        .split_whitespace()
        // A word without a letter or digit is no token at all; FTS5 refuses an empty prefix.
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// The best hits for `q`, grouped by kind. `see` decides each hit before it counts, so what the
/// caller may not see is never returned, nor counted. Nothing hanging on the task `skip` is read.
pub fn query(c: &Connection, q: &str, skip: Option<&str>, see: impl Fn(&Object) -> bool) -> anyhow::Result<Hits> {
    let mut hits = Hits::default();
    let Some(fts) = fts_query(q) else {
        return Ok(hits);
    };
    let mut st = c.prepare_cached(
        "SELECT search.id, search.task_id, COALESCE(t.title, d.title), t.status, t.department_id,
                COALESCE(t.project_id, d.project_id), snippet(search, -1, ?3, ?4, '…', 12)
         FROM search
         LEFT JOIN tasks t ON t.id = search.task_id
         LEFT JOIN documents d ON search.kind = 'document' AND d.id = search.id
         WHERE search MATCH ?1 AND search.kind = ?2 AND (t.id IS NOT NULL OR d.id IS NOT NULL)
           AND (?6 IS NULL OR search.task_id IS NOT ?6)
         ORDER BY rank LIMIT ?5",
    )?;
    for (kind, out) in [
        ("task", &mut hits.tasks),
        ("comment", &mut hits.comments),
        ("document", &mut hits.documents),
        ("result", &mut hits.results),
    ] {
        let rows = st.query_map(params![fts, kind, MARK.0, MARK.1, SCAN, skip], |r| {
            Ok((
                Hit {
                    id: r.get(0)?,
                    task_id: r.get(1)?,
                    title: r.get(2)?,
                    status: r.get(3)?,
                    snippet: r.get(6)?,
                },
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
        for row in rows {
            let (hit, department, project) = row?;
            let project = project.as_deref();
            let object = match &department {
                Some(department) => Object::Task { department, project },
                None => Object::Document { project },
            };
            if see(&object) {
                out.push(hit);
                if out.len() == PER_KIND {
                    break;
                }
            }
        }
    }
    Ok(hits)
}

/// Replaces the indexed result file names of a task.
// shortcut: the delete scans the index for the task; fine for thousands of rows.
pub fn index_results(c: &Connection, task_id: &str, paths: &[String]) -> rusqlite::Result<()> {
    c.execute("DELETE FROM search WHERE kind = 'result' AND task_id = ?1", [task_id])?;
    let mut st =
        c.prepare_cached("INSERT INTO search(kind, id, task_id, title, body) VALUES('result', ?2, ?1, ?2, '')")?;
    for p in paths {
        st.execute(params![task_id, p])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    fn task(c: &Connection, id: &str, project: Option<&str>, title: &str, description: &str) {
        c.execute(
            "INSERT INTO tasks(id, title, description, status, created_ms, updated_ms, department_id, project_id)
             VALUES(?1, ?2, ?3, 'open', 0, 0, 'general', ?4)",
            params![id, title, description, project],
        )
        .unwrap();
    }

    fn ids(h: &[Hit]) -> Vec<&str> {
        h.iter().map(|h| h.id.as_str()).collect()
    }

    fn all(c: &Connection, q: &str) -> Hits {
        query(c, q, None, |_| true).unwrap()
    }

    fn db() -> Connection {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        c.execute(
            "INSERT INTO projects(id, name, created_ms, department_id) VALUES('p1', 'secret', 0, 'general')",
            [],
        )
        .unwrap();
        c
    }

    #[test]
    fn indexes_every_kind_and_finds_word_prefixes() {
        let c = db();
        task(&c, "t1", None, "Set up nightly backups", "Use restic on the NAS");
        c.execute(
            "INSERT INTO comments(id, task_id, author_kind, body, created_ms) VALUES('c1', 't1', 'human', 'Restic needs a password file', 0)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO documents(id, title, body, revision, created_ms, updated_ms) VALUES('d1', 'Backup runbook', 'Check restic snapshots weekly', 1, 0, 0)",
            [],
        )
        .unwrap();
        index_results(&c, "t1", &["reports/restic_log.txt".into()]).unwrap();

        let h = all(&c, "rest");
        assert_eq!(ids(&h.tasks), ["t1"]);
        assert_eq!(ids(&h.comments), ["c1"]);
        assert_eq!(
            h.comments[0].title, "Set up nightly backups",
            "a comment carries its task's title"
        );
        assert_eq!(ids(&h.documents), ["d1"]);
        assert_eq!(ids(&h.results), ["reports/restic_log.txt"]);
        assert_eq!(h.results[0].task_id.as_deref(), Some("t1"));
        assert!(
            h.tasks[0].snippet.contains("\u{2}restic\u{3}"),
            "{}",
            h.tasks[0].snippet
        );
        assert_eq!(h.tasks[0].status.as_deref(), Some("open"));

        // Every word must appear; accents are ignored.
        assert_eq!(ids(&all(&c, "nightly nas").tasks), ["t1"]);
        assert!(all(&c, "nightly mars").tasks.is_empty());
        assert_eq!(ids(&all(&c, "NÁS").tasks), ["t1"]);
        // A second run replaces the names.
        index_results(&c, "t1", &["summary.md".into()]).unwrap();
        assert!(all(&c, "restic_log").results.is_empty());
        assert_eq!(ids(&all(&c, "summary").results), ["summary.md"]);
    }

    #[test]
    fn stays_in_sync_on_update_and_delete() {
        let c = db();
        task(&c, "t1", None, "Old title", "old text");
        c.execute(
            "INSERT INTO comments(id, task_id, author_kind, body, created_ms) VALUES('c1', 't1', 'human', 'first draft', 0)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO documents(id, title, body, revision, created_ms, updated_ms) VALUES('d1', 'Guide', 'alpha', 1, 0, 0)",
            [],
        )
        .unwrap();
        index_results(&c, "t1", &["out.md".into()]).unwrap();

        c.execute(
            "UPDATE tasks SET title='New title', description='fresh text' WHERE id='t1'",
            [],
        )
        .unwrap();
        c.execute("UPDATE tasks SET status='done' WHERE id='t1'", []).unwrap();
        c.execute("UPDATE comments SET body='final version' WHERE id='c1'", [])
            .unwrap();
        c.execute("UPDATE documents SET body='beta' WHERE id='d1'", []).unwrap();
        assert!(all(&c, "old").tasks.is_empty());
        assert!(all(&c, "draft").comments.is_empty());
        assert!(all(&c, "alpha").documents.is_empty());
        let h = all(&c, "fresh");
        assert_eq!(ids(&h.tasks), ["t1"]);
        assert_eq!(h.tasks[0].status.as_deref(), Some("done"));
        assert_eq!(ids(&all(&c, "final").comments), ["c1"]);
        assert_eq!(ids(&all(&c, "beta").documents), ["d1"]);
        let rows = |c: &Connection| -> i64 { c.query_row("SELECT count(*) FROM search", [], |r| r.get(0)).unwrap() };
        assert_eq!(rows(&c), 4, "an update replaces, never adds");

        c.execute("DELETE FROM documents WHERE id='d1'", []).unwrap();
        c.execute("DELETE FROM comments WHERE id='c1'", []).unwrap();
        assert!(all(&c, "beta").documents.is_empty());
        assert!(all(&c, "final").comments.is_empty());
        c.execute("DELETE FROM tasks WHERE id='t1'", []).unwrap();
        assert_eq!(rows(&c), 0, "a task takes its result names along");
    }

    #[test]
    fn existing_rows_are_backfilled() {
        let at = COMPANY_MIGRATIONS
            .iter()
            .position(|m| m.contains("CREATE VIRTUAL TABLE search"))
            .unwrap();
        let c = open_memory(&COMPANY_MIGRATIONS[..at]).unwrap();
        task(&c, "t1", None, "Quarterly report", "");
        c.execute_batch(COMPANY_MIGRATIONS[at]).unwrap();
        assert_eq!(ids(&all(&c, "quarter").tasks), ["t1"]);
        let pending: String = c
            .query_row("SELECT value FROM meta WHERE key='search_results_pending'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(pending, "1");
    }

    #[test]
    fn a_hit_the_reader_may_not_see_never_appears() {
        let c = db();
        task(&c, "open", None, "Budget review", "");
        task(&c, "hidden", Some("p1"), "Budget secret", "");
        c.execute(
            "INSERT INTO comments(id, task_id, author_kind, body, created_ms) VALUES('c1', 'hidden', 'human', 'budget numbers', 0)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO documents(id, project_id, title, body, revision, created_ms, updated_ms) VALUES('d1', 'p1', 'Budget', '', 1, 0, 0)",
            [],
        )
        .unwrap();
        index_results(&c, "hidden", &["budget.xlsx".into()]).unwrap();
        // More hidden hits than one page: they must not crowd out the visible one either.
        for i in 0..PER_KIND {
            task(&c, &format!("h{i}"), Some("p1"), "Budget budget budget", "");
        }
        let outside_p1 = |o: &Object| match *o {
            Object::Task { project, .. } | Object::Document { project } => project != Some("p1"),
            _ => true,
        };
        let h = query(&c, "budget", None, outside_p1).unwrap();
        assert_eq!(ids(&h.tasks), ["open"]);
        assert!(h.comments.is_empty() && h.documents.is_empty() && h.results.is_empty());
        // And what the reader may see, they get.
        assert_eq!(all(&c, "budget").tasks.len(), PER_KIND);
        assert_eq!(ids(&all(&c, "budget").results), ["budget.xlsx"]);
    }

    #[test]
    fn a_skipped_task_takes_no_slot() {
        let c = db();
        task(&c, "own", None, "zebra own", "");
        task(&c, "other", None, "another", "");
        let comment = |id: &str, task: &str, body: &str| {
            c.execute(
                "INSERT INTO comments(id, task_id, author_kind, body, created_ms) VALUES(?1, ?2, 'human', ?3, 0)",
                params![id, task, body],
            )
            .unwrap();
        };
        // More than SCAN, all ranked above the other task's: skipping must happen before the SQL limit.
        for i in 0..SCAN {
            comment(&format!("own{i}"), "own", "zebra zebra zebra");
        }
        comment("theirs", "other", "one zebra among a good many other words here");
        c.execute(
            "INSERT INTO documents(id, title, body, revision, created_ms, updated_ms) VALUES('d1', 'zebra doc', '', 1, 0, 0)",
            [],
        )
        .unwrap();
        index_results(&c, "own", &["zebra.md".into()]).unwrap();

        let h = query(&c, "zebra", Some("own"), |_| true).unwrap();
        assert_eq!(ids(&h.comments), ["theirs"]);
        assert!(h.tasks.is_empty() && h.results.is_empty());
        assert_eq!(ids(&h.documents), ["d1"], "documents have no task and stay");
    }

    #[test]
    fn user_input_never_reaches_fts_syntax() {
        let c = db();
        task(&c, "t1", None, "Fix a-b \"quoted\" NOT x:y", "");
        for q in [
            "foo\"bar",
            "\u{93e}",
            "\u{345}x",
            "a-b",
            "NOT",
            "x:y",
            "",
            "   ",
            "-",
            "*",
            "\"",
            "AND OR",
            "(",
            "^x",
            "NEAR(a b)",
        ] {
            query(&c, q, None, |_| true).unwrap_or_else(|e| panic!("{q:?}: {e}"));
        }
        assert_eq!(ids(&all(&c, "a-b").tasks), ["t1"]);
        assert_eq!(ids(&all(&c, "NOT").tasks), ["t1"]);
        assert_eq!(ids(&all(&c, "x:y").tasks), ["t1"]);
        assert_eq!(ids(&all(&c, "\"quoted").tasks), ["t1"]);
    }
}
