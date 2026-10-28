//! Operations (spec §16): snapshots on demand, updating the binary with a health check and
//! automatic rollback, and rolling back by hand.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::config::Config;
use crate::db::{self, INSTANCE_MIGRATIONS};

/// Copies the instance database and every company database into `data_dir/snapshots/<label>/`.
/// Copies made here are never pruned automatically.
pub fn snapshot_all(cfg: &Config, label: &str) -> anyhow::Result<PathBuf> {
    let dir = cfg.data_dir.join("snapshots").join(label);
    let instance = db::open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    db::snapshot(&instance, &dir, "instance", std::time::Duration::MAX)?;
    let slugs: Vec<String> = instance
        .prepare("SELECT slug FROM companies ORDER BY slug")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for slug in slugs {
        let path = cfg.company_db(&slug);
        if !path.exists() {
            continue;
        }
        let c = open_existing(&path).with_context(|| format!("company {slug}"))?;
        db::snapshot(&c, &dir, &slug, std::time::Duration::MAX)?;
    }
    Ok(dir)
}

/// Opens a database without migrating it: a snapshot taken before an update must show the
/// database as the running (old) binary left it.
fn open_existing(path: &Path) -> anyhow::Result<rusqlite::Connection> {
    let c = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    c.busy_timeout(std::time::Duration::from_secs(10))?;
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::COMPANY_MIGRATIONS;

    #[test]
    fn snapshot_all_copies_every_database() {
        let dir = tempfile::tempdir().unwrap();
        let cfg: Config = toml::from_str(&format!(
            "data_dir = \"{0}/data\"\nrun_dir = \"{0}/run\"",
            dir.path().display()
        ))
        .unwrap();
        crate::front::add_account(&cfg, "a", "subscription").unwrap();
        crate::front::add_company(&cfg, "home", "a").unwrap();
        drop(db::open(&cfg.company_db("home"), COMPANY_MIGRATIONS).unwrap());
        let out = snapshot_all(&cfg, "before-update").unwrap();
        let names: Vec<String> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().any(|n| n.starts_with("instance-")));
        assert!(names.iter().any(|n| n.starts_with("home-")));
    }
}
