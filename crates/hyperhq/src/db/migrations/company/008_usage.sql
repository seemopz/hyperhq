ALTER TABLE runs ADD COLUMN tokens INTEGER;
ALTER TABLE runs ADD COLUMN cost_usd REAL;
ALTER TABLE runs ADD COLUMN model TEXT;
CREATE INDEX runs_ended ON runs(ended_ms);

-- Monthly token limits (spec §13). Agent budgets come from AGENT.md; these are project,
-- department and company budgets.
CREATE TABLE budgets (
    scope TEXT NOT NULL CHECK (scope IN ('project', 'department', 'company')),
    scope_id TEXT NOT NULL,
    monthly_tokens INTEGER NOT NULL CHECK (monthly_tokens > 0),
    PRIMARY KEY (scope, scope_id)
);
