-- The host a task's runs use per label (remote hosts): a retry or resumed session finds the
-- files the previous run left there. Goes with the task or the host.
CREATE TABLE task_hosts (
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    label TEXT NOT NULL,
    host TEXT NOT NULL REFERENCES hosts(name) ON DELETE CASCADE,
    PRIMARY KEY (task_id, label)
);
