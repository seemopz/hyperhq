-- The board lists every open task plus the latest finished ones; reminders scan due dates every second.
CREATE INDEX tasks_status_updated ON tasks(status, updated_ms);
CREATE INDEX tasks_due ON tasks(due_ms) WHERE due_ms IS NOT NULL AND assignee_user_id IS NOT NULL;
