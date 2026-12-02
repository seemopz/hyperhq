-- Permission modes (design 2026-12-02): why auto mode blocked a call, the run whose call is
-- waiting for the decision, and when the decision reached the agent.
ALTER TABLE approvals ADD COLUMN blocked_by TEXT;
ALTER TABLE approvals ADD COLUMN waiting_run TEXT;
ALTER TABLE approvals ADD COLUMN used_ms INTEGER;
