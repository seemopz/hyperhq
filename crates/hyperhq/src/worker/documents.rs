//! Documents (spec §4 "Documents", §10): Markdown pages, company-wide or per project, with a full
//! revision per edit, passage comments and task attachments. An edit names the revision it is
//! based on, so two writers never overwrite each other silently.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::audit::Who;
use crate::db::{new_id, now_ms};

pub const MAX_TITLE: usize = 200;
pub const MAX_BODY: usize = 1024 * 1024;
pub const MAX_QUOTE: usize = 2000;

#[derive(Debug, Clone, Serialize)]
pub struct Document {
    pub id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub body: String,
    pub revision: i64,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub revision: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Revision {
    pub revision: i64,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub author_kind: String,
    pub author_id: Option<String>,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Comment {
    pub id: String,
    pub revision: i64,
    pub quote: String,
    pub body: String,
    pub author_kind: String,
    pub author_id: Option<String>,
    pub created_ms: i64,
    pub resolved_ms: Option<i64>,
}

#[derive(Debug)]
pub enum DocError {
    NotFound,
    Invalid(String),
    /// The edit was based on an older revision; the caller must merge with the current one.
    Conflict {
        current: i64,
    },
    Db(anyhow::Error),
}

impl From<anyhow::Error> for DocError {
    fn from(e: anyhow::Error) -> Self {
        DocError::Db(e)
    }
}

impl From<rusqlite::Error> for DocError {
    fn from(e: rusqlite::Error) -> Self {
        DocError::Db(e.into())
    }
}

fn validate(title: &str, body: &str) -> Result<(), DocError> {
    if title.trim().is_empty() || title.chars().count() > MAX_TITLE {
        return Err(DocError::Invalid(format!("a title needs 1 to {MAX_TITLE} characters")));
    }
    if body.len() > MAX_BODY {
        return Err(DocError::Invalid("a document may hold at most 1 MiB".into()));
    }
    Ok(())
}

fn taken(c: &Connection, project: Option<&str>, title: &str, except: &str) -> anyhow::Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM documents WHERE COALESCE(project_id,'')=COALESCE(?1,'') AND title=?2 AND id<>?3)",
        params![project, title, except],
        |r| r.get(0),
    )?)
}

fn add_revision(c: &Connection, d: &Document, who: Who) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO document_revisions(document_id, revision, title, body, author_kind, author_id, created_ms)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![d.id, d.revision, d.title, d.body, who.kind, who.id, d.updated_ms],
    )?;
    Ok(())
}

pub fn create(c: &Connection, project: Option<&str>, title: &str, body: &str, who: Who) -> Result<Document, DocError> {
    let title = title.trim();
    validate(title, body)?;
    if taken(c, project, title, "")? {
        return Err(DocError::Invalid(format!("a document titled {title:?} exists already")));
    }
    let now = now_ms();
    let d = Document {
        id: new_id(),
        project_id: project.map(str::to_owned),
        title: title.to_owned(),
        body: body.to_owned(),
        revision: 1,
        created_ms: now,
        updated_ms: now,
    };
    c.execute(
        "INSERT INTO documents(id, project_id, title, body, revision, created_ms, updated_ms) VALUES(?1, ?2, ?3, ?4, 1, ?5, ?5)",
        params![d.id, d.project_id, d.title, d.body, now],
    )?;
    add_revision(c, &d, who)?;
    Ok(d)
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Document> {
    Ok(Document {
        id: r.get(0)?,
        project_id: r.get(1)?,
        title: r.get(2)?,
        body: r.get(3)?,
        revision: r.get(4)?,
        created_ms: r.get(5)?,
        updated_ms: r.get(6)?,
    })
}

const COLUMNS: &str = "id, project_id, title, body, revision, created_ms, updated_ms";

pub fn get(c: &Connection, id: &str) -> anyhow::Result<Option<Document>> {
    Ok(
        c.query_row(&format!("SELECT {COLUMNS} FROM documents WHERE id=?1"), [id], row)
            .optional()?,
    )
}

pub fn by_title(c: &Connection, project: Option<&str>, title: &str) -> anyhow::Result<Option<Document>> {
    Ok(c.query_row(
        &format!("SELECT {COLUMNS} FROM documents WHERE COALESCE(project_id,'')=COALESCE(?1,'') AND title=?2"),
        params![project, title.trim()],
        row,
    )
    .optional()?)
}

fn summaries(c: &Connection, sql: &str, p: impl rusqlite::Params) -> anyhow::Result<Vec<Summary>> {
    let mut q = c.prepare(sql)?;
    Ok(q.query_map(p, |r| {
        Ok(Summary {
            id: r.get(0)?,
            project_id: r.get(1)?,
            title: r.get(2)?,
            revision: r.get(3)?,
            updated_ms: r.get(4)?,
        })
    })?
    .collect::<Result<_, _>>()?)
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Summary>> {
    summaries(
        c,
        "SELECT id, project_id, title, revision, updated_ms FROM documents ORDER BY title COLLATE NOCASE",
        [],
    )
}

/// Documents whose title or text contains `query` (case-insensitive for ASCII), best (title) first.
pub fn search(c: &Connection, query: &str, limit: i64) -> anyhow::Result<Vec<Summary>> {
    let pattern = format!(
        "%{}%",
        query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
    );
    summaries(
        c,
        "SELECT id, project_id, title, revision, updated_ms FROM documents
         WHERE title LIKE ?1 ESCAPE '\\' OR body LIKE ?1 ESCAPE '\\'
         ORDER BY (title LIKE ?1 ESCAPE '\\') DESC, updated_ms DESC LIMIT ?2",
        params![pattern, limit],
    )
}

/// Saves a new revision if `base` is the current one.
pub fn update(
    c: &Connection,
    id: &str,
    title: Option<&str>,
    body: &str,
    base: i64,
    who: Who,
) -> Result<Document, DocError> {
    let mut d = get(c, id)?.ok_or(DocError::NotFound)?;
    if d.revision != base {
        return Err(DocError::Conflict { current: d.revision });
    }
    let title = title.map(str::trim).unwrap_or(&d.title).to_owned();
    validate(&title, body)?;
    if title == d.title && body == d.body {
        return Ok(d);
    }
    if taken(c, d.project_id.as_deref(), &title, &d.id)? {
        return Err(DocError::Invalid(format!("a document titled {title:?} exists already")));
    }
    d.title = title;
    d.body = body.to_owned();
    d.revision += 1;
    d.updated_ms = now_ms();
    c.execute(
        "UPDATE documents SET title=?2, body=?3, revision=?4, updated_ms=?5 WHERE id=?1",
        params![d.id, d.title, d.body, d.revision, d.updated_ms],
    )?;
    add_revision(c, &d, who)?;
    Ok(d)
}

pub fn revisions(c: &Connection, id: &str) -> anyhow::Result<Vec<Revision>> {
    let mut q = c.prepare(
        "SELECT revision, title, author_kind, author_id, created_ms FROM document_revisions
         WHERE document_id=?1 ORDER BY revision DESC",
    )?;
    Ok(q.query_map([id], |r| {
        Ok(Revision {
            revision: r.get(0)?,
            title: r.get(1)?,
            body: None,
            author_kind: r.get(2)?,
            author_id: r.get(3)?,
            created_ms: r.get(4)?,
        })
    })?
    .collect::<Result<_, _>>()?)
}

pub fn revision(c: &Connection, id: &str, n: i64) -> anyhow::Result<Option<Revision>> {
    Ok(c.query_row(
        "SELECT revision, title, body, author_kind, author_id, created_ms FROM document_revisions
         WHERE document_id=?1 AND revision=?2",
        params![id, n],
        |r| {
            Ok(Revision {
                revision: r.get(0)?,
                title: r.get(1)?,
                body: Some(r.get(2)?),
                author_kind: r.get(3)?,
                author_id: r.get(4)?,
                created_ms: r.get(5)?,
            })
        },
    )
    .optional()?)
}

/// A comment on a passage of the current revision; the quote must appear in it.
pub fn add_comment(c: &Connection, doc: &str, quote: &str, body: &str, who: Who) -> Result<Comment, DocError> {
    let d = get(c, doc)?.ok_or(DocError::NotFound)?;
    if quote.trim().is_empty() || quote.len() > MAX_QUOTE || !d.body.contains(quote) {
        return Err(DocError::Invalid(
            "quote a passage of the current text (at most 2000 bytes)".into(),
        ));
    }
    if body.trim().is_empty() {
        return Err(DocError::Invalid("a comment needs text".into()));
    }
    let cm = Comment {
        id: new_id(),
        revision: d.revision,
        quote: quote.to_owned(),
        body: body.to_owned(),
        author_kind: who.kind.to_owned(),
        author_id: Some(who.id.to_owned()),
        created_ms: now_ms(),
        resolved_ms: None,
    };
    c.execute(
        "INSERT INTO document_comments(id, document_id, revision, quote, body, author_kind, author_id, created_ms)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            cm.id,
            doc,
            cm.revision,
            cm.quote,
            cm.body,
            cm.author_kind,
            cm.author_id,
            cm.created_ms
        ],
    )?;
    Ok(cm)
}

pub fn comments(c: &Connection, doc: &str) -> anyhow::Result<Vec<Comment>> {
    let mut q = c.prepare(
        "SELECT id, revision, quote, body, author_kind, author_id, created_ms, resolved_ms FROM document_comments
         WHERE document_id=?1 ORDER BY created_ms, id",
    )?;
    Ok(q.query_map([doc], |r| {
        Ok(Comment {
            id: r.get(0)?,
            revision: r.get(1)?,
            quote: r.get(2)?,
            body: r.get(3)?,
            author_kind: r.get(4)?,
            author_id: r.get(5)?,
            created_ms: r.get(6)?,
            resolved_ms: r.get(7)?,
        })
    })?
    .collect::<Result<_, _>>()?)
}

pub fn resolve_comment(c: &Connection, doc: &str, comment: &str) -> anyhow::Result<bool> {
    Ok(c.execute(
        "UPDATE document_comments SET resolved_ms=?3 WHERE id=?2 AND document_id=?1 AND resolved_ms IS NULL",
        params![doc, comment, now_ms()],
    )? > 0)
}

pub fn attach(c: &Connection, task: &str, doc: &str) -> anyhow::Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO task_documents(task_id, document_id) VALUES(?1, ?2)",
        params![task, doc],
    )?;
    Ok(())
}

pub fn detach(c: &Connection, task: &str, doc: &str) -> anyhow::Result<bool> {
    Ok(c.execute(
        "DELETE FROM task_documents WHERE task_id=?1 AND document_id=?2",
        params![task, doc],
    )? > 0)
}

pub fn attached(c: &Connection, task: &str) -> anyhow::Result<Vec<Summary>> {
    summaries(
        c,
        "SELECT d.id, d.project_id, d.title, d.revision, d.updated_ms FROM documents d
         JOIN task_documents td ON td.document_id=d.id WHERE td.task_id=?1 ORDER BY d.title COLLATE NOCASE",
        [task],
    )
}

pub fn tasks_of(c: &Connection, doc: &str) -> anyhow::Result<Vec<(String, String)>> {
    let mut q = c.prepare(
        "SELECT t.id, t.title FROM tasks t JOIN task_documents td ON td.task_id=t.id WHERE td.document_id=?1
         ORDER BY t.created_ms DESC",
    )?;
    Ok(q.query_map([doc], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    const ME: Who = Who {
        kind: "human",
        id: "u1",
    };

    #[test]
    fn edits_keep_revisions_and_refuse_stale_bases() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let d = create(&c, None, " Runbook ", "step one", ME).unwrap();
        assert_eq!((d.title.as_str(), d.revision), ("Runbook", 1));
        let d2 = update(&c, &d.id, None, "step one\nstep two", 1, ME).unwrap();
        assert_eq!(d2.revision, 2);
        // A second writer still on revision 1 must not overwrite revision 2.
        assert!(matches!(
            update(&c, &d.id, None, "other", 1, ME),
            Err(DocError::Conflict { current: 2 })
        ));
        let revs = revisions(&c, &d.id).unwrap();
        assert_eq!(revs.iter().map(|r| r.revision).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!(
            revision(&c, &d.id, 1).unwrap().unwrap().body.as_deref(),
            Some("step one")
        );
        // An unchanged save makes no revision.
        assert_eq!(
            update(&c, &d.id, None, "step one\nstep two", 2, ME).unwrap().revision,
            2
        );
    }

    #[test]
    fn titles_are_unique_per_project() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        create(&c, None, "Notes", "", ME).unwrap();
        assert!(matches!(create(&c, None, "Notes", "", ME), Err(DocError::Invalid(_))));
        assert!(by_title(&c, None, "Notes").unwrap().is_some());
        assert!(matches!(create(&c, None, " ", "", ME), Err(DocError::Invalid(_))));
    }

    #[test]
    fn comments_quote_the_current_text() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let d = create(&c, None, "Spec", "The cache is cleared hourly.", ME).unwrap();
        assert!(matches!(
            add_comment(&c, &d.id, "not in the text", "?", ME),
            Err(DocError::Invalid(_))
        ));
        let cm = add_comment(&c, &d.id, "cleared hourly", "Why hourly?", ME).unwrap();
        assert!(resolve_comment(&c, &d.id, &cm.id).unwrap());
        assert!(!resolve_comment(&c, &d.id, &cm.id).unwrap());
        assert!(comments(&c, &d.id).unwrap()[0].resolved_ms.is_some());
    }

    #[test]
    fn search_finds_titles_first_and_escapes_wildcards() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        create(&c, None, "Deploy", "how we ship", ME).unwrap();
        create(&c, None, "Notes", "deploy on fridays? never", ME).unwrap();
        let hits = search(&c, "deploy", 10).unwrap();
        assert_eq!(
            hits.iter().map(|h| h.title.as_str()).collect::<Vec<_>>(),
            vec!["Deploy", "Notes"]
        );
        assert!(search(&c, "%", 10).unwrap().is_empty());
    }
}
