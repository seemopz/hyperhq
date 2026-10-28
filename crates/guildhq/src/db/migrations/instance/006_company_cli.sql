-- A company may stay on a probed CLI version of its own instead of the instance's active one (spec §6.10).
ALTER TABLE companies ADD COLUMN cli_version TEXT REFERENCES cli_versions(version);
