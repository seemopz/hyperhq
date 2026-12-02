-- Whether a webhook firing puts the request body into the task it creates.
ALTER TABLE routines ADD COLUMN pass_body INTEGER NOT NULL DEFAULT 0;
