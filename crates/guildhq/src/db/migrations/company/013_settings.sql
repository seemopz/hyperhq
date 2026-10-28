-- Company settings; a row with a project_id overrides the company value for that project.
CREATE TABLE settings (
    key TEXT NOT NULL,
    project_id TEXT NOT NULL DEFAULT '',
    value TEXT NOT NULL,
    PRIMARY KEY (key, project_id)
);
