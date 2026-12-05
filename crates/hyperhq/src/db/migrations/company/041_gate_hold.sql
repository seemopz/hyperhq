-- HyperGate (§8.11): a call that still waits for its request holds it from the poll loop until
-- `held_until_ms`; `result` is the gate's v2 result (exit code, output, cut) as JSON.
ALTER TABLE gate_requests ADD COLUMN held_until_ms INTEGER NOT NULL DEFAULT 0;
ALTER TABLE gate_requests ADD COLUMN result TEXT;
