-- The company's skill library (spec §9): Claude Code skills, one folder of files each.
CREATE TABLE skills (
    name TEXT PRIMARY KEY,
    description TEXT NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE TABLE skill_files (
    skill TEXT NOT NULL,
    path TEXT NOT NULL,
    content TEXT NOT NULL,
    PRIMARY KEY (skill, path)
);
