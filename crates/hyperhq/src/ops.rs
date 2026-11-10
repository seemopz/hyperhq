//! Operations (spec §16): snapshots on demand, updating the binary with a health check and
//! automatic rollback, and rolling back by hand.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;

use crate::config::Config;
use crate::db;

/// Where admin snapshots go (`<label>/` below). Not `snapshots/`, which belongs to the front's
/// own six-hourly copies: a root-made directory there would lock the front out.
pub fn admin_snapshot_dir(cfg: &Config) -> PathBuf {
    cfg.data_dir.join("admin-snapshots")
}

/// Copies the instance database (`instance-<time>.db`) and every company database
/// (`company-<slug>-<time>.db`) into `admin-snapshots/<label>/`; never pruned automatically.
/// Nothing is migrated: this also runs with an older binary after a failed update.
pub fn snapshot_all(cfg: &Config, label: &str) -> anyhow::Result<PathBuf> {
    let dir = admin_snapshot_dir(cfg).join(label);
    let instance = open_existing(&cfg.instance_db()).context("the instance database")?;
    db::snapshot(&instance, &dir, "instance", std::time::Duration::MAX)?;
    for slug in company_slugs(&instance)? {
        let path = cfg.company_db(&slug);
        if !path.exists() {
            continue;
        }
        let c = open_existing(&path).with_context(|| format!("company {slug}"))?;
        db::snapshot(&c, &dir, &format!("company-{slug}"), std::time::Duration::MAX)?;
    }
    Ok(dir)
}

fn company_slugs(instance: &rusqlite::Connection) -> anyhow::Result<Vec<String>> {
    Ok(instance
        .prepare("SELECT slug FROM companies ORDER BY slug")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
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
        // The units run this path (ops/systemd); a build output is never the target by accident.
        let target = target.map_or_else(|| PathBuf::from("/usr/local/bin/hyperhq"), Path::to_owned);
        Ok(UpdatePlan {
            target,
            new: new.to_owned(),
            systemctl: std::env::var("HYPERHQ_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into()),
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
    let instance = open_existing(&cfg.instance_db()).context("the instance database")?;
    let slugs = company_slugs(&instance)?;
    let mut units = vec!["hyperhq-front.service".to_owned()];
    units.extend(slugs.iter().map(|s| format!("hyperhq-worker@{s}.service")));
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

/// Why a `/health` answer that is not a success counts as unhealthy: the `problems` it lists.
fn health_problems(status: reqwest::StatusCode, body: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let problems: Vec<&str> = v["problems"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str())
        .collect();
    if problems.is_empty() {
        format!("/health answered {status} without a list of problems")
    } else {
        format!("/health reported: {}", problems.join(", "))
    }
}

/// Waits for `/health` to turn ok; the error says what the last attempt saw.
async fn healthy(plan: &UpdatePlan) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .expect("http client");
    let deadline = tokio::time::Instant::now() + plan.health_timeout;
    let mut why = "/health did not answer".to_owned();
    while tokio::time::Instant::now() < deadline {
        why = match client.get(&plan.health_url).send().await {
            Ok(r) if r.status().is_success() => return Ok(()),
            Ok(r) => health_problems(r.status(), &r.text().await.unwrap_or_default()),
            Err(_) => "/health did not answer".to_owned(),
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(why)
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
        "{} is not a working hyperhq binary",
        plan.new.display()
    );
    let same = match (plan.new.canonicalize(), plan.target.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    anyhow::ensure!(
        !same,
        "the new binary is the installed one ({}); pass the build output",
        plan.target.display()
    );
    anyhow::ensure!(
        plan.target.exists(),
        "{} is not installed (use --target)",
        plan.target.display()
    );
    let units = units(cfg)?;
    let label = format!("before-update-{}", chrono::Utc::now().format("%Y%m%dT%H%M%SZ"));
    let snaps = snapshot_all(cfg, &label)?;
    install_copy(&plan.target, &plan.previous())?;
    install_copy(&plan.new, &plan.target)?;
    // A failed restart is as bad as an unhealthy one: go back either way.
    let started = restart(plan, &units);
    let why = match &started {
        Ok(()) => healthy(plan).await,
        Err(e) => Err(e.to_string()),
    };
    let Err(why) = why else {
        prune_update_snapshots(cfg, KEEP_UPDATE_SNAPSHOTS);
        return Ok(snaps);
    };
    install_copy(&plan.previous(), &plan.target).context("putting the previous binary back")?;
    let back = restart(plan, &units).is_ok() && healthy(plan).await.is_ok();
    anyhow::bail!(
        "the new binary did not {} within {} s ({why}); the previous one is back{}. Snapshots: {}",
        if started.is_ok() { "turn healthy" } else { "start" },
        plan.health_timeout.as_secs(),
        if back {
            ""
        } else {
            " but is not healthy either (a database migrated by the new binary? see `admin rollback --restore`)"
        },
        snaps.display()
    )
}

/// Snapshots `admin update` takes are kept for the last few updates only; labelled ones from
/// `admin snapshot` stay until removed by hand.
const KEEP_UPDATE_SNAPSHOTS: usize = 5;

fn prune_update_snapshots(cfg: &Config, keep: usize) {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(admin_snapshot_dir(cfg))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("before-update-"))
        .map(|e| e.path())
        .collect();
    // The label carries the UTC time, so names sort by age.
    dirs.sort();
    for d in dirs.iter().rev().skip(keep) {
        if let Err(e) = std::fs::remove_dir_all(d) {
            tracing::warn!("removing old update snapshot {}: {e}", d.display());
        }
    }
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
    if let Err(why) = healthy(plan).await {
        anyhow::bail!("the previous binary is back but not healthy: {why}");
    }
    Ok(())
}

/// Copies `instance-<time>.db` and `company-<slug>-<time>.db` back over the live databases (the
/// newest per name). Every copy is written and synced first, then all are renamed into place,
/// so a failure halfway leaves the live databases as they were.
fn restore_snapshots(cfg: &Config, dir: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let mut newest: std::collections::BTreeMap<String, PathBuf> = Default::default();
    for e in std::fs::read_dir(dir)?.flatten() {
        let f = e.file_name().to_string_lossy().into_owned();
        let Some((name, _)) = f.strip_suffix(".db").and_then(|s| s.rsplit_once('-')) else {
            continue;
        };
        if name != "instance" && !name.starts_with("company-") {
            continue;
        }
        // Time stamps sort as text, so the largest file name is the newest copy.
        let keep = newest
            .get(name)
            .is_none_or(|p| p.file_name().is_some_and(|n| *n.to_string_lossy() < *f));
        if keep {
            newest.insert(name.to_owned(), e.path());
        }
    }
    let mut staged = Vec::new();
    for (name, snap) in newest {
        let live = match name.strip_prefix("company-") {
            Some(slug) => cfg.company_db(slug),
            None => cfg.instance_db(),
        };
        let owner = std::fs::metadata(&live).ok().map(|m| (m.uid(), m.gid()));
        let tmp = with_suffix(&live, ".restore");
        std::fs::copy(&snap, &tmp).with_context(|| format!("copying {}", snap.display()))?;
        std::fs::File::open(&tmp)?.sync_all()?;
        if let Some((uid, gid)) = owner {
            nix::unistd::chown(
                &tmp,
                Some(nix::unistd::Uid::from_raw(uid)),
                Some(nix::unistd::Gid::from_raw(gid)),
            )
            .with_context(|| format!("giving {} back to its owner", live.display()))?;
        }
        staged.push((tmp, live));
    }
    for (tmp, live) in staged {
        for side in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(with_suffix(&live, side));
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
        .context("reading the front's key (run this as the hyperhq user)")?;
    let worker = crate::uds::Client::new(cfg.worker_socket(company));
    let headers = [
        ("x-hyperhq-front", secret.trim()),
        ("x-hyperhq-user-id", "system:skills-import"),
        ("x-hyperhq-user-name", "skills import"),
        ("x-hyperhq-instance-admin", "1"),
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
        for t in ["20260101T000000Z", "20260102T000000Z", "20260103T000000Z"] {
            std::fs::create_dir_all(admin_snapshot_dir(&cfg).join(format!("before-update-{t}"))).unwrap();
        }
        std::fs::create_dir_all(admin_snapshot_dir(&cfg).join("by-hand")).unwrap();
        prune_update_snapshots(&cfg, 2);
        let mut left: Vec<String> = std::fs::read_dir(admin_snapshot_dir(&cfg))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "before-update-20260102T000000Z",
                "before-update-20260103T000000Z",
                "by-hand"
            ]
        );
        let out = snapshot_all(&cfg, "before-update").unwrap();
        let names: Vec<String> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().any(|n| n.starts_with("instance-")));
        assert!(names.iter().any(|n| n.starts_with("company-home-")));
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
        let target = script("hyperhq", "echo old");
        let new = script("hyperhq-new", "echo new");
        let systemctl = script("systemctl", &format!("echo \"$@\" >> {}/systemctl.log", dir.display()));
        let app = axum::Router::new().route(
            "/health",
            axum::routing::get(move || async move {
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    r#"{"status":"degraded","problems":["sandbox_off","scheduler_stale"]}"#,
                )
            }),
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
        assert_eq!(log.trim(), "restart hyperhq-front.service hyperhq-worker@home.service");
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
        assert!(
            err.contains("(/health reported: sandbox_off, scheduler_stale)"),
            "{err}"
        );
        assert_eq!(
            health_problems(reqwest::StatusCode::BAD_GATEWAY, ""),
            "/health answered 502 Bad Gateway without a list of problems"
        );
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

    #[tokio::test]
    async fn a_failed_restart_rolls_back_and_the_same_binary_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, mut plan) = stage(dir.path(), 200).await;
        let same = UpdatePlan {
            new: plan.target.clone(),
            target: plan.target.clone(),
            systemctl: plan.systemctl.clone(),
            health_url: plan.health_url.clone(),
            health_timeout: plan.health_timeout,
        };
        assert!(
            update(&cfg, &same)
                .await
                .unwrap_err()
                .to_string()
                .contains("is the installed one")
        );
        // systemctl fails the first time (a worker unit cannot start), then works.
        let flaky = dir.path().join("flaky-systemctl");
        std::fs::write(
            &flaky,
            format!(
                "#!/bin/sh\nif [ -e {0}/failed-once ]; then exit 0; fi\ntouch {0}/failed-once\nexit 1\n",
                dir.path().display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&flaky, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        plan.systemctl = flaky.display().to_string();
        let err = update(&cfg, &plan).await.unwrap_err().to_string();
        assert!(err.contains("did not start"), "{err}");
        assert!(
            std::fs::read_to_string(&plan.target).unwrap().contains("echo old"),
            "rolled back"
        );
    }

    #[test]
    fn snapshots_and_units_never_migrate_or_refuse_a_newer_database() {
        let dir = tempfile::tempdir().unwrap();
        let cfg: Config = toml::from_str(&format!(
            "data_dir = \"{0}/data\"\nrun_dir = \"{0}/run\"",
            dir.path().display()
        ))
        .unwrap();
        crate::front::add_account(&cfg, "a", "subscription").unwrap();
        crate::front::add_company(&cfg, "instance", "a").unwrap();
        // As if a newer binary had migrated it.
        rusqlite::Connection::open(cfg.instance_db())
            .unwrap()
            .pragma_update(None, "user_version", 999)
            .unwrap();
        assert_eq!(units(&cfg).unwrap().len(), 2);
        let out = snapshot_all(&cfg, "x").unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| {
                e.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .split('-')
                    .take(2)
                    .collect::<Vec<_>>()
                    .join("-")
            })
            .collect();
        names.sort();
        // A company called "instance" cannot overwrite the instance database's copy.
        assert!(
            names
                .iter()
                .all(|n| n.starts_with("instance-") || n == "company-instance"),
            "{names:?}"
        );
    }
}
