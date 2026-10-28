-- Documents mirrored to Nextcloud folders (spec §4): one folder per project ('' = company-wide)
-- and which document is which file (with what each side looked like at the last pass).
CREATE TABLE nextcloud_folders (
    project_id TEXT PRIMARY KEY,
    path TEXT NOT NULL
);
CREATE TABLE doc_files (
    document_id TEXT PRIMARY KEY REFERENCES documents(id),
    path TEXT NOT NULL UNIQUE,
    etag TEXT NOT NULL,
    doc_revision INTEGER NOT NULL
);
