//! SQLite access: one file per company, one small instance file.
//!
//! Migrations are plain SQL files applied in order and tracked with `PRAGMA user_version`.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::Context;
use rusqlite::Connection;

pub const COMPANY_MIGRATIONS: &[&str] = &[
    include_str!("migrations/company/001_init.sql"),
    include_str!("migrations/company/002_domain.sql"),
    include_str!("migrations/company/003_deps.sql"),
    include_str!("migrations/company/004_agents.sql"),
    include_str!("migrations/company/005_service_keys.sql"),
    include_str!("migrations/company/006_mcp.sql"),
    include_str!("migrations/company/007_secrets.sql"),
    include_str!("migrations/company/008_usage.sql"),
    include_str!("migrations/company/009_routines.sql"),
    include_str!("migrations/company/010_chats.sql"),
    include_str!("migrations/company/011_sessions.sql"),
    include_str!("migrations/company/012_people.sql"),
    include_str!("migrations/company/013_settings.sql"),
    include_str!("migrations/company/014_documents.sql"),
    include_str!("migrations/company/015_plans.sql"),
    include_str!("migrations/company/016_templates.sql"),
    include_str!("migrations/company/017_notifications.sql"),
    include_str!("migrations/company/018_connectors.sql"),
    include_str!("migrations/company/019_mails.sql"),
    include_str!("migrations/company/020_gates.sql"),
    include_str!("migrations/company/021_nextcloud.sql"),
    include_str!("migrations/company/022_nextcloud_files.sql"),
    include_str!("migrations/company/023_skills.sql"),
    include_str!("migrations/company/024_deck_fingerprint.sql"),
    include_str!("migrations/company/025_project_connectors.sql"),
    include_str!("migrations/company/026_task_indexes.sql"),
    include_str!("migrations/company/027_notes.sql"),
    include_str!("migrations/company/028_credentials.sql"),
    include_str!("migrations/company/029_search.sql"),
    include_str!("migrations/company/030_hosts.sql"),
    include_str!("migrations/company/031_task_hosts.sql"),
    include_str!("migrations/company/032_notification_ref.sql"),
    include_str!("migrations/company/033_runners.sql"),
    include_str!("migrations/company/034_run_runner.sql"),
    include_str!("migrations/company/035_runner_sudo.sql"),
    include_str!("migrations/company/036_question_choices.sql"),
    include_str!("migrations/company/037_routine_pass_body.sql"),
    include_str!("migrations/company/038_secret_grant_scopes.sql"),
    include_str!("migrations/company/039_approval_passes.sql"),
    include_str!("migrations/company/040_project_archive.sql"),
    include_str!("migrations/company/041_gate_hold.sql"),
    include_str!("migrations/company/042_results_follow_tasks.sql"),
    include_str!("migrations/company/043_chat_steps.sql"),
    include_str!("migrations/company/044_chat_timings.sql"),
    include_str!("migrations/company/045_steered_comments.sql"),
    include_str!("migrations/company/046_task_reads.sql"),
    include_str!("migrations/company/047_project_repo_secret.sql"),
];
pub const INSTANCE_MIGRATIONS: &[&str] = &[
    include_str!("migrations/instance/001_init.sql"),
    include_str!("migrations/instance/002_users.sql"),
    include_str!("migrations/instance/003_cli.sql"),
    include_str!("migrations/instance/004_channels.sql"),
    include_str!("migrations/instance/005_directory.sql"),
    include_str!("migrations/instance/006_company_cli.sql"),
    include_str!("migrations/instance/007_system_notices.sql"),
    include_str!("migrations/instance/008_usernames.sql"),
    include_str!("migrations/instance/009_drop_accounts.sql"),
    include_str!("migrations/instance/010_notify_settings.sql"),
    include_str!("migrations/instance/011_telegram_sent.sql"),
    include_str!("migrations/instance/012_telegram_sent_ref.sql"),
    include_str!("migrations/instance/013_telegram_chats.sql"),
    include_str!("migrations/instance/014_telegram_poll.sql"),
];

pub fn open(path: &Path, migrations: &[&str]) -> anyhow::Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    // Create the file 0600 ourselves: SQLite would use the umask (0644 under sudo), and it gives
    // the WAL and shared-memory files the database file's mode.
    if !path.exists() {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path);
    }
    let mut conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.pragma_update(None, "journal_mode", "wal")?;
    conn.pragma_update(None, "foreign_keys", "on")?;
    // FULL: an acknowledged enqueue survives a power loss (spec: queued work is never lost).
    conn.pragma_update(None, "synchronous", "full")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    migrate(&mut conn, migrations).with_context(|| format!("migrating {}", path.display()))?;
    Ok(conn)
}

/// How often databases are copied, and how long copies are kept (spec §16).
pub const SNAPSHOT_EVERY: std::time::Duration = std::time::Duration::from_secs(6 * 3600);
pub const SNAPSHOT_KEEP: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// Writes a consistent copy of the open database (`VACUUM INTO`, safe while it is in use) to
/// `dir/<name>-<UTC time>.db`, readable by the owner only, and removes this name's copies older
/// than `keep`. Of copies older than a day only the newest of each day stays.
pub fn snapshot(
    conn: &Connection,
    dir: &Path,
    name: &str,
    keep: std::time::Duration,
) -> anyhow::Result<std::path::PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
    let path = dir.join(format!("{name}-{stamp}.db"));
    conn.execute("VACUUM INTO ?1", [path.to_str().context("snapshot path is not UTF-8")?])
        .with_context(|| format!("writing {}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    // VACUUM INTO does not sync its output.
    std::fs::File::open(&path)?.sync_all()?;
    // `Duration::MAX` (keep for ever) has no cutoff.
    let Some(cutoff) = std::time::SystemTime::now().checked_sub(keep) else {
        return Ok(path);
    };
    let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 3600);
    let mut newest_of_day: std::collections::HashMap<u64, (std::time::SystemTime, std::path::PathBuf)> =
        Default::default();
    for e in std::fs::read_dir(dir)?.flatten() {
        let fname = e.file_name().to_string_lossy().into_owned();
        if !fname.starts_with(&format!("{name}-")) || !fname.ends_with(".db") || e.path() == path {
            continue;
        }
        let Ok(t) = e.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if t < cutoff {
            let _ = std::fs::remove_file(e.path());
        } else if t < day_ago {
            let day = t
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() / 86_400);
            let keep_this = newest_of_day.get(&day).is_none_or(|(kept, _)| t > *kept);
            let dropped = if keep_this {
                newest_of_day.insert(day, (t, e.path())).map(|(_, p)| p)
            } else {
                Some(e.path())
            };
            if let Some(p) = dropped {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    Ok(path)
}

/// When the newest `name-*.db` copy in `dir` was written (ms since the epoch), for `/health`.
pub fn newest_snapshot_ms(dir: &Path, name: &str) -> Option<i64> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&format!("{name}-")))
        .filter_map(|e| e.metadata().and_then(|m| m.modified()).ok())
        .max()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

/// Takes a snapshot every `SNAPSHOT_EVERY` (at start too, unless a recent copy exists, so a
/// crash loop does not fill the disk). It reads through a connection of its own, so the copy
/// never holds the database lock the scheduler and the API use. Failures are logged.
pub async fn snapshot_loop(db_path: std::path::PathBuf, dir: std::path::PathBuf, name: &'static str) {
    let newest = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&format!("{name}-")))
        .filter_map(|e| e.metadata().and_then(|m| m.modified()).ok())
        .max();
    if let Some(age) = newest.and_then(|t| t.elapsed().ok())
        && age < SNAPSHOT_EVERY
    {
        tokio::time::sleep(SNAPSHOT_EVERY - age).await;
    }
    loop {
        let (p, d) = (db_path.clone(), dir.clone());
        let res = tokio::task::spawn_blocking(move || {
            let c = Connection::open_with_flags(&p, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            c.busy_timeout(std::time::Duration::from_secs(30))?;
            snapshot(&c, &d, name, SNAPSHOT_KEEP)
        })
        .await;
        match res {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::warn!("snapshot of {name} failed: {e:#}"),
            Err(e) => tracing::warn!("snapshot of {name} failed: {e}"),
        }
        tokio::time::sleep(SNAPSHOT_EVERY).await;
    }
}

pub fn open_memory(migrations: &[&str]) -> anyhow::Result<Connection> {
    let mut conn = Connection::open_in_memory()?;
    conn.pragma_update(None, "foreign_keys", "on")?;
    migrate(&mut conn, migrations)?;
    Ok(conn)
}

fn migrate(conn: &mut Connection, migrations: &[&str]) -> anyhow::Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let current = current as usize;
    if current > migrations.len() {
        anyhow::bail!(
            "database schema version {current} is newer than this binary ({})",
            migrations.len()
        );
    }
    for (i, sql) in migrations.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

/// Shared connection used from async code. SQLite work runs on the blocking pool.
#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

impl Db {
    pub fn new(conn: Connection) -> Self {
        Db(Arc::new(Mutex::new(conn)))
    }

    pub async fn call<T, F>(&self, f: F) -> anyhow::Result<T>
    where
        F: FnOnce(&mut Connection) -> anyhow::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let inner = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            f(&mut conn)
        })
        .await?
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `user_version` is the position in the list, so file `NNN_` must sit at position NNN.
    /// Two branches that each add a migration can merge into the wrong order without a conflict.
    #[test]
    fn migration_files_are_listed_in_number_order() {
        let src = include_str!("mod.rs");
        for dir in ["company", "instance"] {
            let marker = format!("include_str!(\"migrations/{dir}/");
            let numbers: Vec<usize> = src
                .lines()
                .filter_map(|l| l.trim().strip_prefix(marker.as_str()))
                .map(|rest| rest[..3].parse().unwrap())
                .collect();
            let expected: Vec<usize> = (1..=numbers.len()).collect();
            assert_eq!(numbers, expected, "{dir} migrations out of order");
        }
        assert_eq!(
            src.matches("include_str!(\"migrations/company/").count(),
            COMPANY_MIGRATIONS.len()
        );
        assert_eq!(
            src.matches("include_str!(\"migrations/instance/").count(),
            INSTANCE_MIGRATIONS.len()
        );
    }

    #[test]
    fn company_migrations_apply_and_are_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.db");
        drop(open(&p, COMPANY_MIGRATIONS).unwrap());
        let c = open(&p, COMPANY_MIGRATIONS).unwrap();
        let mode: String = c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        let version: i64 = c.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(version as usize, COMPANY_MIGRATIONS.len());
        assert!(
            c.execute(
                "INSERT INTO tasks(id,title,description,status,created_ms,updated_ms) VALUES('t','x','','weird',0,0)",
                []
            )
            .is_err()
        );
    }

    /// An instance from before 009 (vm-hyperhq: account `main`, its company on a pinned CLI).
    #[test]
    fn dropping_accounts_keeps_the_company() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("i.db");
        let c = open(&p, &INSTANCE_MIGRATIONS[..8]).unwrap();
        c.execute_batch(
            "INSERT INTO accounts(id, kind, paused_until_ms) VALUES('main', 'subscription', 5);
             INSERT INTO cli_versions(version, path, status, installed_ms) VALUES('2.1.0', '/x', 'active', 0);
             INSERT INTO companies(slug, account_id, created_ms, cli_version) VALUES('home', 'main', 7, '2.1.0');",
        )
        .unwrap();
        drop(c);
        let c = open(&p, INSTANCE_MIGRATIONS).unwrap();
        let row: (String, i64, Option<String>) = c
            .query_row("SELECT slug, created_ms, cli_version FROM companies", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(row, ("home".into(), 7, Some("2.1.0".into())));
        let gone: i64 = c
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='accounts'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(gone, 0);
        // The pin still points at a known version.
        assert!(c.execute("UPDATE companies SET cli_version='9.9.9'", []).is_err());
    }

    #[test]
    fn widening_grant_scopes_drops_only_project_secret_grants() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.db");
        let c = open(&p, &COMPANY_MIGRATIONS[..37]).unwrap();
        c.execute_batch(
            "INSERT INTO grants(scope, scope_id, kind, name) VALUES
             ('department', 'd', 'secret', 'A'), ('project', 'p', 'secret', 'B'), ('project', 'p', 'connector', 'gh');",
        )
        .unwrap();
        drop(c);
        let c = open(&p, COMPANY_MIGRATIONS).unwrap();
        let left: String = c
            .query_row(
                "SELECT group_concat(scope || ':' || name, ',') FROM (SELECT * FROM grants ORDER BY name)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, "department:A,project:gh");
        c.execute("INSERT INTO grants VALUES('company', 'company', 'secret', 'A')", [])
            .unwrap();
    }

    #[test]
    fn database_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("i.db");
        let c = open(&p, INSTANCE_MIGRATIONS).unwrap();
        c.execute("INSERT INTO companies(slug, created_ms) VALUES('a', 0)", [])
            .unwrap();
        for f in ["i.db", "i.db-wal"] {
            let mode = std::fs::metadata(dir.path().join(f)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{f}");
        }
    }

    #[test]
    fn newer_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("i.db");
        let c = open(&p, INSTANCE_MIGRATIONS).unwrap();
        c.pragma_update(None, "user_version", 99).unwrap();
        drop(c);
        assert!(open(&p, INSTANCE_MIGRATIONS).is_err());
    }

    #[test]
    fn snapshots_are_private_readable_copies_and_old_ones_go() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let c = open(&dir.path().join("c.db"), COMPANY_MIGRATIONS).unwrap();
        c.execute(
            "INSERT INTO mission(id, text, updated_ms) VALUES(1, 'keep this', 0)",
            [],
        )
        .unwrap();
        let snaps = dir.path().join("snapshots");
        let stale = snaps.join("company-20200101T000000.000Z.db");
        std::fs::create_dir_all(&snaps).unwrap();
        std::fs::write(&stale, "old").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 24 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let p = snapshot(&c, &snaps, "company", SNAPSHOT_KEEP).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!stale.exists(), "copies older than a week are removed");
        // Older than a day: one copy per day stays (the newest); recent ones all stay.
        let aged = |file: &str, hours: u64| {
            let f = snaps.join(file);
            std::fs::write(&f, "x").unwrap();
            let t = std::time::UNIX_EPOCH
                + std::time::Duration::from_secs(
                    (std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs()
                        / 86_400
                        - 3)
                        * 86_400
                        + hours * 3600,
                );
            std::fs::File::options()
                .write(true)
                .open(&f)
                .unwrap()
                .set_modified(t)
                .unwrap();
            f
        };
        let (early, late) = (aged("company-a.db", 1), aged("company-b.db", 13));
        let recent = snaps.join("company-c.db");
        std::fs::write(&recent, "x").unwrap();
        snapshot(&c, &snaps, "company", SNAPSHOT_KEEP).unwrap();
        assert!(!early.exists() && late.exists() && recent.exists());
        let copy = Connection::open(&p).unwrap();
        let text: String = copy.query_row("SELECT text FROM mission", [], |r| r.get(0)).unwrap();
        assert_eq!(text, "keep this");
    }
}
