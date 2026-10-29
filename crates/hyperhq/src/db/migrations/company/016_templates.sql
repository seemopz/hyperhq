-- Agent templates from git repositories pinned to a commit (spec §11), and personal agents.
CREATE TABLE template_sources (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    url TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
-- Templates people may create personal agents from (approved by an admin).
CREATE TABLE template_approvals (
    source_id TEXT NOT NULL REFERENCES template_sources(id),
    path TEXT NOT NULL,
    PRIMARY KEY (source_id, path)
);
ALTER TABLE agents ADD COLUMN owner_user_id TEXT;
-- Where the agent came from: "<source name>@<commit>:<path>".
ALTER TABLE agents ADD COLUMN template TEXT;
