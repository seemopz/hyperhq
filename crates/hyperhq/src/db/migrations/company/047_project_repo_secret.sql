-- The secret whose token opens the project's private https://github.com/ repository for the
-- worker's clone and fetches. NULL: GITHUB_TOKEN_NO_MERGE, else GITHUB_TOKEN, if either exists.
ALTER TABLE projects ADD COLUMN repo_secret TEXT;
