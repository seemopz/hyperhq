//! Notes (org model spec §9): a person's Markdown text, private until its author shares it with
//! a department, a project or one person. Who may read one is `authz::visible`; this module only
//! stores, and tells for whom a note is shared.

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::db::{new_id, now_ms};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    /// `department`, `project` or `user`.
    pub kind: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub id: String,
    pub author_id: String,
    pub author: String,
    pub body: String,
    pub task_id: Option<String>,
    pub updated_ms: i64,
    /// The reader wrote it.
    pub own: bool,
    /// With whom it is shared; only its author learns this.
    pub shares: Vec<Share>,
    /// Shared with the reader it was loaded for (input to `authz::visible`).
    #[serde(skip)]
    pub shared: bool,
}

/// ?1 is the reader. A share reaches the person named, the members and lead of the department
/// named, or, for a project, the people of its department and those with a right on it.
const SELECT: &str = "WITH mine(department_id) AS (
        SELECT department_id FROM department_members WHERE user_id=?1
        UNION SELECT id FROM departments WHERE lead_user_id=?1)
    SELECT n.id, n.author_id, COALESCE(m.name, n.author_id), n.body, n.task_id, n.updated_ms,
        EXISTS(SELECT 1 FROM note_shares s WHERE s.note_id=n.id AND (
            (s.kind='user' AND s.target_id=?1)
            OR (s.kind='department' AND s.target_id IN (SELECT department_id FROM mine))
            OR (s.kind='project' AND (
                s.target_id IN (SELECT project_id FROM project_rights WHERE user_id=?1)
                OR s.target_id IN (SELECT id FROM projects WHERE department_id IN (SELECT department_id FROM mine))))))
    AS shared
    FROM notes n LEFT JOIN members m ON m.user_id=n.author_id";

/// The note with `id`, or without one the notes `reader` wrote or is shared, newest first, each
/// as `reader` would get it. The caller still asks `authz::visible` for each.
pub fn load(c: &Connection, reader: &str, id: Option<&str>) -> anyhow::Result<Vec<Note>> {
    let mut q = c.prepare(&format!(
        "{SELECT} WHERE n.id=?2 OR (?2 IS NULL AND (n.author_id=?1 OR shared)) ORDER BY n.updated_ms DESC, n.id"
    ))?;
    let mut notes: Vec<Note> = q
        .query_map(params![reader, id], |r| {
            Ok(Note {
                id: r.get(0)?,
                author_id: r.get(1)?,
                author: r.get(2)?,
                body: r.get(3)?,
                task_id: r.get(4)?,
                updated_ms: r.get(5)?,
                own: r.get::<_, String>(1)? == reader,
                shares: vec![],
                shared: r.get(6)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    for n in notes.iter_mut().filter(|n| n.own) {
        n.shares = c
            .prepare("SELECT kind, target_id FROM note_shares WHERE note_id=?1 ORDER BY kind, target_id")?
            .query_map([&n.id], |r| {
                Ok(Share {
                    kind: r.get(0)?,
                    id: r.get(1)?,
                })
            })?
            .collect::<Result<_, _>>()?;
    }
    Ok(notes)
}

pub fn create(c: &Connection, author: &str, body: &str) -> anyhow::Result<String> {
    let id = new_id();
    c.execute(
        "INSERT INTO notes(id, author_id, body, created_ms, updated_ms) VALUES(?1, ?2, ?3, ?4, ?4)",
        params![id, author, body, now_ms()],
    )?;
    Ok(id)
}

/// Replaces the text, the shares, or both.
pub fn update(c: &Connection, id: &str, body: Option<&str>, shares: Option<&[Share]>) -> anyhow::Result<()> {
    if let Some(body) = body {
        c.execute(
            "UPDATE notes SET body=?2, updated_ms=?3 WHERE id=?1",
            params![id, body, now_ms()],
        )?;
    }
    if let Some(shares) = shares {
        c.execute("DELETE FROM note_shares WHERE note_id=?1", [id])?;
        for s in shares {
            c.execute(
                "INSERT OR IGNORE INTO note_shares(note_id, kind, target_id) VALUES(?1, ?2, ?3)",
                params![id, s.kind, s.id],
            )?;
        }
    }
    Ok(())
}

pub fn delete(c: &Connection, id: &str) -> anyhow::Result<()> {
    c.execute("DELETE FROM notes WHERE id=?1", [id])?;
    Ok(())
}

pub fn link_task(c: &Connection, id: &str, task: &str) -> anyhow::Result<()> {
    c.execute("UPDATE notes SET task_id=?2 WHERE id=?1", params![id, task])?;
    Ok(())
}

/// A task's title for a note: its first line that says something, without heading marks.
pub fn title(body: &str) -> Option<String> {
    body.lines()
        .map(|l| l.trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(80).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_is_the_first_line_with_text() {
        assert_eq!(title("\n## Idea: a bot \n\nmore").as_deref(), Some("Idea: a bot"));
        assert_eq!(title(&"x".repeat(200)).map(|t| t.len()), Some(80));
        assert_eq!(title(" \n#\n"), None);
    }
}
