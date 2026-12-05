-- HyperGate (§8.11): a call that still waits for its request holds it from the poll loop until
-- `held_until_ms`; `result` is the gate's v2 result (exit code, output, cut) as JSON, kept until
-- the agent has it. `body` is the submit body, sent again with the same request id until the gate
-- takes it; `key` is what was asked, so a retry of the same call finds its request (NULL once
-- the answer is delivered).
ALTER TABLE gate_requests ADD COLUMN held_until_ms INTEGER NOT NULL DEFAULT 0;
ALTER TABLE gate_requests ADD COLUMN result TEXT;
ALTER TABLE gate_requests ADD COLUMN body TEXT;
ALTER TABLE gate_requests ADD COLUMN key TEXT;
