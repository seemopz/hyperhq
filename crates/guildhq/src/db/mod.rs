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
];
pub const INSTANCE_MIGRATIONS: &[&str] = &[
    include_str!("migrations/instance/001_init.sql"),
    include_str!("migrations/instance/002_users.sql"),
    include_str!("migrations/instance/003_cli.sql"),
    include_str!("migrations/instance/004_channels.sql"),
    include_str!("migrations/instance/005_directory.sql"),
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

    #[test]
    fn database_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("i.db");
        let c = open(&p, INSTANCE_MIGRATIONS).unwrap();
        c.execute("INSERT INTO accounts(id, kind) VALUES('a', 'subscription')", [])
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
}
