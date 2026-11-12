-- Billing accounts are gone: Claude credentials live per company and department (company 028).
-- SQLite cannot drop a column that is part of a foreign key, so `companies` is rebuilt; `accounts`
-- goes last, once nothing references it.
CREATE TABLE companies_new (
    slug TEXT PRIMARY KEY,
    created_ms INTEGER NOT NULL,
    cli_version TEXT REFERENCES cli_versions(version)
);
INSERT INTO companies_new(slug, created_ms, cli_version) SELECT slug, created_ms, cli_version FROM companies;
DROP TABLE companies;
ALTER TABLE companies_new RENAME TO companies;
DROP TABLE accounts;
