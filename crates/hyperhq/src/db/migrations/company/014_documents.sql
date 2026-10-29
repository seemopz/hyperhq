-- Documents (wiki pages) with full revisions, passage comments and task attachments (spec §4, §10).
CREATE TABLE documents (
    id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(id),
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    revision INTEGER NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX documents_title ON documents (COALESCE(project_id, ''), title);

CREATE TABLE document_revisions (
    document_id TEXT NOT NULL REFERENCES documents(id),
    revision INTEGER NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    author_kind TEXT NOT NULL,
    author_id TEXT,
    created_ms INTEGER NOT NULL,
    PRIMARY KEY (document_id, revision)
);

-- A comment quotes the passage it is about; it is outdated once the passage is gone.
CREATE TABLE document_comments (
    id TEXT PRIMARY KEY,
    document_id TEXT NOT NULL REFERENCES documents(id),
    revision INTEGER NOT NULL,
    quote TEXT NOT NULL,
    body TEXT NOT NULL,
    author_kind TEXT NOT NULL,
    author_id TEXT,
    created_ms INTEGER NOT NULL,
    resolved_ms INTEGER
);
CREATE INDEX document_comments_doc ON document_comments (document_id, created_ms);

CREATE TABLE task_documents (
    task_id TEXT NOT NULL REFERENCES tasks(id),
    document_id TEXT NOT NULL REFERENCES documents(id),
    PRIMARY KEY (task_id, document_id)
);
