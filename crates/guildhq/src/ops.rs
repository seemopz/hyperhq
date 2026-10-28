//! Operations (spec §16): snapshots on demand, updating the binary with a health check and
//! automatic rollback, and rolling back by hand.

use std::path::{Path, PathBuf};
use std::time::Duration;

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

/// What an update touches; `systemctl` and the health URL can be replaced in tests.
pub struct UpdatePlan {
    /// The installed binary (what the units run).
    pub target: PathBuf,
    /// The binary to install.
    pub new: PathBuf,
    pub systemctl: String,
    pub health_url: String,
    pub health_timeout: Duration,
}

impl UpdatePlan {
    pub fn new(cfg: &Config, new: &Path, target: Option<&Path>) -> anyhow::Result<Self> {
        let target = match target {
            Some(t) => t.to_owned(),
            None => std::env::current_exe()?.canonicalize()?,
        };
        Ok(UpdatePlan {
            target,
            new: new.to_owned(),
            systemctl: std::env::var("GUILDHQ_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into()),
            health_url: format!("http://{}/health", cfg.front.listen),
            health_timeout: Duration::from_secs(60),
        })
    }

    fn previous(&self) -> PathBuf {
        with_suffix(&self.target, ".previous")
    }
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The units to restart: the front and every company's worker.
fn units(cfg: &Config) -> anyhow::Result<Vec<String>> {
    let instance = db::open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    let slugs: Vec<String> = instance
        .prepare("SELECT slug FROM companies ORDER BY slug")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut units = vec!["guildhq-front.service".to_owned()];
    units.extend(slugs.iter().map(|s| format!("guildhq-worker@{s}.service")));
    Ok(units)
}

fn restart(plan: &UpdatePlan, units: &[String]) -> anyhow::Result<()> {
    let st = std::process::Command::new(&plan.systemctl)
        .arg("restart")
        .args(units)
        .status()
        .with_context(|| format!("running {}", plan.systemctl))?;
    anyhow::ensure!(st.success(), "systemctl restart failed ({st})");
    Ok(())
}

async fn healthy(plan: &UpdatePlan) -> bool {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .expect("http client");
    let deadline = tokio::time::Instant::now() + plan.health_timeout;
    while tokio::time::Instant::now() < deadline {
        if let Ok(r) = client.get(&plan.health_url).send().await
            && r.status().is_success()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

/// Puts `from` in place of `to` by renaming a copy next to it, so the swap is atomic.
fn install_copy(from: &Path, to: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = with_suffix(to, ".new");
    std::fs::copy(from, &tmp).with_context(|| format!("copying {} next to {}", from.display(), to.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, to).with_context(|| format!("replacing {}", to.display()))?;
    Ok(())
}

/// Spec §16: snapshot first, swap the binary, restart, and roll back by itself when `/health`
/// does not turn healthy. Returns the snapshot directory.
pub async fn update(cfg: &Config, plan: &UpdatePlan) -> anyhow::Result<PathBuf> {
    let version = std::process::Command::new(&plan.new)
        .arg("--version")
        .output()
        .with_context(|| format!("running {} --version", plan.new.display()))?;
    anyhow::ensure!(
        version.status.success(),
        "{} is not a working guildhq binary",
        plan.new.display()
    );
    let units = units(cfg)?;
    let label = format!("before-update-{}", chrono::Utc::now().format("%Y%m%dT%H%M%SZ"));
    let snaps = snapshot_all(cfg, &label)?;
    install_copy(&plan.target, &plan.previous())?;
    install_copy(&plan.new, &plan.target)?;
    restart(plan, &units)?;
    if healthy(plan).await {
        return Ok(snaps);
    }
    install_copy(&plan.previous(), &plan.target)?;
    restart(plan, &units)?;
    let back = healthy(plan).await;
    anyhow::bail!(
        "the new binary did not turn healthy within {} s; the previous one is back{}. Snapshots: {}",
        plan.health_timeout.as_secs(),
        if back {
            ""
        } else {
            " but is not healthy either (a database migrated by the new binary? see `admin rollback --restore`)"
        },
        snaps.display()
    )
}

/// Returns to the previous binary; with `restore`, first puts the databases of that snapshot
/// directory back (units stopped meanwhile, file owners kept).
pub async fn rollback(cfg: &Config, plan: &UpdatePlan, restore: Option<&Path>) -> anyhow::Result<()> {
    anyhow::ensure!(
        plan.previous().exists(),
        "there is no previous binary ({})",
        plan.previous().display()
    );
    let units = units(cfg)?;
    if let Some(dir) = restore {
        let st = std::process::Command::new(&plan.systemctl)
            .arg("stop")
            .args(&units)
            .status()?;
        anyhow::ensure!(st.success(), "systemctl stop failed ({st})");
        restore_snapshots(cfg, dir)?;
    }
    let failed = with_suffix(&plan.target, ".failed");
    install_copy(&plan.target, &failed)?;
    install_copy(&plan.previous(), &plan.target)?;
    restart(plan, &units)?;
    anyhow::ensure!(healthy(plan).await, "the previous binary is back but /health is not ok");
    Ok(())
}

/// Copies `<name>-<time>.db` files back over the live databases (the newest per name).
fn restore_snapshots(cfg: &Config, dir: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let mut newest: std::collections::BTreeMap<String, PathBuf> = Default::default();
    for e in std::fs::read_dir(dir)?.flatten() {
        let f = e.file_name().to_string_lossy().into_owned();
        let Some((name, _)) = f.strip_suffix(".db").and_then(|s| s.rsplit_once('-')) else {
            continue;
        };
        // Time stamps sort as text, so the largest file name is the newest copy.
        let keep = newest
            .get(name)
            .is_none_or(|p| p.file_name().is_some_and(|n| *n.to_string_lossy() < *f));
        if keep {
            newest.insert(name.to_owned(), e.path());
        }
    }
    for (name, snap) in newest {
        let live = if name == "instance" {
            cfg.instance_db()
        } else {
            cfg.company_db(&name)
        };
        let owner = std::fs::metadata(&live).ok().map(|m| (m.uid(), m.gid()));
        for side in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(with_suffix(&live, side));
        }
        let tmp = with_suffix(&live, ".restore");
        std::fs::copy(&snap, &tmp)?;
        if let Some((uid, gid)) = owner {
            nix::unistd::chown(
                &tmp,
                Some(nix::unistd::Uid::from_raw(uid)),
                Some(nix::unistd::Gid::from_raw(gid)),
            )
            .with_context(|| format!("giving {} back to its owner", live.display()))?;
        }
        std::fs::rename(&tmp, &live)?;
    }
    Ok(())
}

/// The text files of one skill folder (relative path → text); links and binary files are left
/// out and named in the second list.
pub fn read_skill_dir(dir: &Path) -> anyhow::Result<(std::collections::BTreeMap<String, String>, Vec<String>)> {
    let mut files = std::collections::BTreeMap::new();
    let mut skipped = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)?.flatten() {
            let meta = e.path().symlink_metadata()?;
            let rel = e.path().strip_prefix(dir)?.to_string_lossy().into_owned();
            if meta.is_dir() {
                stack.push(e.path());
            } else if meta.is_file() {
                match std::fs::read_to_string(e.path()) {
                    Ok(t) => {
                        files.insert(rel, t);
                    }
                    Err(_) => skipped.push(rel),
                }
            } else {
                skipped.push(rel);
            }
        }
    }
    Ok((files, skipped))
}

/// Imports every skill folder under `from` (each with a `SKILL.md`, as in `~/.claude/skills`)
/// into a company, through its worker. Run it as the front's user: it speaks with the front's key.
pub async fn import_skills(cfg: &Config, company: &str, from: &Path) -> anyhow::Result<Vec<String>> {
    let secret = std::fs::read_to_string(cfg.data_dir.join("front.secret"))
        .context("reading the front's key (run this as the guildhq user)")?;
    let worker = crate::uds::Client::new(cfg.worker_socket(company));
    let headers = [
        ("x-guildhq-front", secret.trim()),
        ("x-guildhq-user-id", "system:skills-import"),
        ("x-guildhq-user-name", "skills import"),
        ("x-guildhq-instance-admin", "1"),
        ("content-type", "application/json"),
    ];
    let mut report = Vec::new();
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(from)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("SKILL.md").is_file() && p.symlink_metadata().is_ok_and(|m| m.is_dir()))
        .collect();
    dirs.sort();
    for d in dirs {
        let name = d.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        let (files, skipped) = read_skill_dir(&d)?;
        let body = serde_json::to_vec(&serde_json::json!({ "files": files }))?;
        let r = worker
            .request(
                axum::http::Method::PUT,
                &format!("/skills/{name}"),
                &headers,
                body.into(),
            )
            .await
            .with_context(|| format!("reaching the worker of {company}"))?;
        let mut line = if r.status.is_success() {
            format!("{name}: imported ({} files)", files.len())
        } else {
            format!("{name}: refused: {}", String::from_utf8_lossy(&r.body))
        };
        if !skipped.is_empty() {
            line.push_str(&format!("; skipped {}", skipped.join(", ")));
        }
        report.push(line);
    }
    Ok(report)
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

    /// A config with one company, a fake binary pair, a recording systemctl and a health endpoint
    /// that answers `status`.
    async fn stage(dir: &Path, status: u16) -> (Config, UpdatePlan) {
        use std::os::unix::fs::PermissionsExt;
        let cfg: Config = toml::from_str(&format!(
            "data_dir = \"{0}/data\"\nrun_dir = \"{0}/run\"",
            dir.display()
        ))
        .unwrap();
        crate::front::add_account(&cfg, "a", "subscription").unwrap();
        crate::front::add_company(&cfg, "home", "a").unwrap();
        let script = |name: &str, body: &str| {
            let p = dir.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let target = script("guildhq", "echo old");
        let new = script("guildhq-new", "echo new");
        let systemctl = script("systemctl", &format!("echo \"$@\" >> {}/systemctl.log", dir.display()));
        let app = axum::Router::new().route(
            "/health",
            axum::routing::get(move || async move { axum::http::StatusCode::from_u16(status).unwrap() }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await });
        let plan = UpdatePlan {
            target,
            new,
            systemctl: systemctl.display().to_string(),
            health_url: format!("http://{addr}/health"),
            health_timeout: Duration::from_secs(2),
        };
        (cfg, plan)
    }

    #[tokio::test]
    async fn a_healthy_update_keeps_the_new_binary_and_the_old_one_as_previous() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, plan) = stage(dir.path(), 200).await;
        let snaps = update(&cfg, &plan).await.unwrap();
        assert!(std::fs::read_to_string(&plan.target).unwrap().contains("echo new"));
        assert!(std::fs::read_to_string(plan.previous()).unwrap().contains("echo old"));
        assert!(
            std::fs::read_dir(snaps).unwrap().count() >= 1,
            "snapshots before the swap"
        );
        let log = std::fs::read_to_string(dir.path().join("systemctl.log")).unwrap();
        assert_eq!(log.trim(), "restart guildhq-front.service guildhq-worker@home.service");
        // And back again by hand.
        rollback(&cfg, &plan, None).await.unwrap();
        assert!(std::fs::read_to_string(&plan.target).unwrap().contains("echo old"));
    }

    #[tokio::test]
    async fn an_unhealthy_update_rolls_back_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, plan) = stage(dir.path(), 503).await;
        let err = update(&cfg, &plan).await.unwrap_err().to_string();
        assert!(err.contains("did not turn healthy"), "{err}");
        assert!(std::fs::read_to_string(&plan.target).unwrap().contains("echo old"));
        let restarts = std::fs::read_to_string(dir.path().join("systemctl.log")).unwrap();
        assert_eq!(
            restarts.lines().count(),
            2,
            "restarted with the new, then the old binary"
        );
    }

    #[test]
    fn restoring_a_snapshot_puts_the_databases_back() {
        let dir = tempfile::tempdir().unwrap();
        let cfg: Config = toml::from_str(&format!(
            "data_dir = \"{0}/data\"\nrun_dir = \"{0}/run\"",
            dir.path().display()
        ))
        .unwrap();
        crate::front::add_account(&cfg, "a", "subscription").unwrap();
        crate::front::add_company(&cfg, "home", "a").unwrap();
        let c = db::open(&cfg.company_db("home"), COMPANY_MIGRATIONS).unwrap();
        c.execute("INSERT INTO mission(id, text, updated_ms) VALUES(1, 'before', 0)", [])
            .unwrap();
        let snaps = snapshot_all(&cfg, "x").unwrap();
        c.execute("UPDATE mission SET text='after'", []).unwrap();
        drop(c);
        restore_snapshots(&cfg, &snaps).unwrap();
        let c = db::open(&cfg.company_db("home"), COMPANY_MIGRATIONS).unwrap();
        let text: String = c.query_row("SELECT text FROM mission", [], |r| r.get(0)).unwrap();
        assert_eq!(text, "before");
    }

    #[test]
    fn skill_folders_are_read_as_text_without_links() {
        let dir = tempfile::tempdir().unwrap();
        let skill = dir.path().join("deploy");
        std::fs::create_dir_all(skill.join("scripts")).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\ndescription: d\n---\n").unwrap();
        std::fs::write(skill.join("scripts/run.sh"), "echo").unwrap();
        std::fs::write(skill.join("logo.png"), [0xff, 0xfe, 0x00]).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", skill.join("passwd")).unwrap();
        let (files, skipped) = read_skill_dir(&skill).unwrap();
        assert_eq!(files.keys().collect::<Vec<_>>(), ["SKILL.md", "scripts/run.sh"]);
        assert_eq!(skipped.len(), 2);
    }
}
