-- The company's connector library (spec §9): MCP servers agents may use, as JSON.
CREATE TABLE connectors (
    name TEXT PRIMARY KEY,
    config TEXT NOT NULL,
    updated_ms INTEGER NOT NULL
);

-- What a department or project may use (org model §7): a run receives a secret or connector of
-- its agent only if the task's department or project was granted it.
CREATE TABLE grants (
    scope TEXT NOT NULL CHECK (scope IN ('department', 'project')),
    scope_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('secret', 'connector')),
    name TEXT NOT NULL,
    PRIMARY KEY (scope, scope_id, kind, name)
);
