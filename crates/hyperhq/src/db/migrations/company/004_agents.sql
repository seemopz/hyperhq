ALTER TABLE agents ADD COLUMN description TEXT NOT NULL DEFAULT '';
ALTER TABLE agents ADD COLUMN title TEXT;
ALTER TABLE agents ADD COLUMN role TEXT;
ALTER TABLE agents ADD COLUMN reports_to TEXT;
ALTER TABLE agents ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;
-- The full AGENT.md frontmatter as JSON (connectors, skills, secrets, permissions, budget, …).
ALTER TABLE agents ADD COLUMN front TEXT NOT NULL DEFAULT '{}';

CREATE TABLE agent_revisions (
    agent_id TEXT NOT NULL REFERENCES agents(id),
    rev INTEGER NOT NULL,
    body TEXT NOT NULL,
    actor_kind TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (agent_id, rev)
);
