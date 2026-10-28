-- The company's connector library (spec §9): MCP servers agents may use, as JSON.
CREATE TABLE connectors (
    name TEXT PRIMARY KEY,
    config TEXT NOT NULL,
    updated_ms INTEGER NOT NULL
);
