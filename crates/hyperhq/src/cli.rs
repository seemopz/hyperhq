//! Pinned claude CLI versions (spec §6.10): a new version is installed next to the old one,
//! activated only after a probe run succeeds, and can be rolled back.

use std::process::Stdio;

use anyhow::{Context, bail};
use rusqlite::{Connection, OptionalExtension, params};
use tokio::io::AsyncWriteExt;

use crate::config::Config;
use crate::db::{INSTANCE_MIGRATIONS, now_ms, open};
use crate::stream::{StreamEvent, parse_line};

fn valid_version(v: &str) -> bool {
    v.len() <= 40
        && v.starts_with(|c: char| c.is_ascii_alphanumeric())
        && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
}

/// The active CLI, if one was installed and probed.
pub fn active(c: &Connection) -> anyhow::Result<Option<String>> {
    Ok(
        c.query_row("SELECT path FROM cli_versions WHERE status='active'", [], |r| r.get(0))
            .optional()?,
    )
}

/// The CLI a company's runs use: its own pinned version while that is still a probed one, else the
/// instance's active version.
pub fn for_company(c: &Connection, slug: &str) -> anyhow::Result<Option<String>> {
    let pinned: Option<String> = c
        .query_row(
            "SELECT v.path FROM companies co JOIN cli_versions v ON v.version=co.cli_version
             WHERE co.slug=?1 AND v.status IN ('active', 'previous')",
            [slug],
            |r| r.get(0),
        )
        .optional()?;
    match pinned {
        Some(p) => Ok(Some(p)),
        None => active(c),
    }
}

/// Pins `slug` to an installed and probed `version`, or (`None`) lets it follow the instance's
/// active version again. Workers pick the change up within a minute.
pub fn pin(cfg: &Config, slug: &str, version: Option<&str>) -> anyhow::Result<()> {
    let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    if let Some(v) = version {
        let status: Option<String> = c
            .query_row("SELECT status FROM cli_versions WHERE version=?1", [v], |r| r.get(0))
            .optional()?;
        anyhow::ensure!(
            matches!(status.as_deref(), Some("active" | "previous")),
            "{v} is not an installed version that passed its probe (see admin cli-install)"
        );
    }
    let tx = c.unchecked_transaction()?;
    anyhow::ensure!(
        tx.execute(
            "UPDATE companies SET cli_version=?2 WHERE slug=?1",
            params![slug, version]
        )? == 1,
        "no company {slug:?}"
    );
    tx.execute(
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, 'system:admin-cli', 'cli.pin', ?2, ?3)",
        params![now_ms(), slug, serde_json::json!({ "version": version }).to_string()],
    )?;
    tx.commit()?;
    Ok(())
}

/// One `-p` run that must end with a successful `result` event.
pub async fn probe(bin: &std::path::Path, model: &str) -> anyhow::Result<()> {
    // Run in the install directory, never wherever the admin happens to stand.
    let cwd = bin
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(std::path::Path::new("/"));
    let mut child = tokio::process::Command::new(bin)
        .current_dir(cwd)
        .args(["-p", "--output-format", "stream-json", "--verbose", "--model", model])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {}", bin.display()))?;
    let mut stdin = child.stdin.take().expect("piped");
    stdin.write_all(b"Reply with exactly: ok").await?;
    drop(stdin);
    let out = tokio::time::timeout(std::time::Duration::from_secs(180), child.wait_with_output())
        .await
        .context("probe run timed out")??;
    let ok = out
        .stdout
        .split(|b| *b == b'\n')
        .any(|l| matches!(parse_line(l), StreamEvent::Result(r) if r.is_success()));
    if !ok {
        bail!(
            "probe run did not succeed: {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(400)
                .collect::<String>()
        );
    }
    Ok(())
}

/// Probes the active CLI with the credentials in this process's environment.
pub async fn probe_active(cfg: &Config) -> anyhow::Result<String> {
    let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    let Some(path) = active(&c)? else {
        bail!("no claude CLI is active yet (admin cli-install <version>)");
    };
    probe(std::path::Path::new(&path), &cfg.cli_probe_model).await?;
    Ok(path)
}

/// Installs `version` with the configured installer, probes it, and activates it on success.
pub async fn install(cfg: &Config, version: &str) -> anyhow::Result<String> {
    if !valid_version(version) {
        bail!("invalid version {version:?}");
    }
    let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    let status: Option<String> = c
        .query_row("SELECT status FROM cli_versions WHERE version=?1", [version], |r| {
            r.get(0)
        })
        .optional()?;
    if matches!(status.as_deref(), Some("active" | "previous")) {
        bail!(
            "{version} is {} already; installing it again would change a CLI in use",
            status.unwrap_or_default()
        );
    }
    // Install into a fresh directory and move it into place only when the installer succeeded,
    // so a live directory is never half-overwritten.
    let dir = cfg.cli_dir(version);
    let staging = dir.with_extension("installing");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let cmd = cfg
        .cli_installer
        .replace("{dir}", &staging.display().to_string())
        .replace("{version}", version);
    let st = tokio::process::Command::new("sh").args(["-c", &cmd]).status().await?;
    if !st.success() {
        let _ = std::fs::remove_dir_all(&staging);
        bail!("installer failed ({st}): {cmd}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&staging, &dir)?;
    let bin = dir.join("bin").join("claude");
    c.execute(
        "INSERT INTO cli_versions(version, path, status, installed_ms) VALUES(?1, ?2, 'candidate', ?3)
         ON CONFLICT(version) DO UPDATE SET path=?2, status='candidate', installed_ms=?3",
        params![version, bin.display().to_string(), now_ms()],
    )?;
    if let Err(e) = probe(&bin, &cfg.cli_probe_model).await {
        c.execute(
            "UPDATE cli_versions SET status='failed', checked_ms=?2, detail=?3 WHERE version=?1",
            params![version, now_ms(), format!("{e:#}")],
        )?;
        return Err(e.context(format!("{version} stays inactive")));
    }
    let tx = c.unchecked_transaction()?;
    tx.execute("UPDATE cli_versions SET status='previous' WHERE status='active'", [])?;
    tx.execute(
        "UPDATE cli_versions SET status='active', checked_ms=?2 WHERE version=?1",
        params![version, now_ms()],
    )?;
    tx.execute(
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, 'system:admin-cli', 'cli.activate', ?2, '{}')",
        params![now_ms(), version],
    )?;
    tx.commit()?;
    Ok(bin.display().to_string())
}

/// Swaps the active and the most recent previous version.
pub fn rollback(cfg: &Config) -> anyhow::Result<String> {
    let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    let prev: Option<String> = c
        .query_row(
            "SELECT version FROM cli_versions WHERE status='previous' ORDER BY checked_ms DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let prev = prev.context("no previous CLI version to roll back to")?;
    let tx = c.unchecked_transaction()?;
    tx.execute("UPDATE cli_versions SET status='previous' WHERE status='active'", [])?;
    tx.execute(
        "UPDATE cli_versions SET status='active', checked_ms=?2 WHERE version=?1",
        params![prev, now_ms()],
    )?;
    tx.execute(
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, 'system:admin-cli', 'cli.rollback', ?2, '{}')",
        params![now_ms(), prev],
    )?;
    tx.commit()?;
    Ok(prev)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(dir: &std::path::Path, fake_model: &str) -> Config {
        let fake = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fake-claude");
        toml::from_str(&format!(
            "data_dir = {:?}\nrun_dir = {:?}\ncli_installer = \"mkdir -p {{dir}}/bin && cp {} {{dir}}/bin/claude\"\ncli_probe_model = {:?}",
            dir.join("data"),
            dir.join("run"),
            fake.display(),
            fake_model
        ))
        .unwrap()
    }

    #[tokio::test]
    async fn activation_requires_passing_probe_and_rollback_restores_previous() {
        let dir = tempfile::tempdir().unwrap();
        let good = cfg(dir.path(), "fake:success");
        let p1 = install(&good, "1.0.0").await.unwrap();
        let c = open(&good.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        assert_eq!(active(&c).unwrap(), Some(p1.clone()));
        // A version whose probe fails never becomes active.
        let bad = cfg(dir.path(), "fake:crash");
        assert!(install(&bad, "2.0.0").await.is_err());
        assert_eq!(active(&c).unwrap(), Some(p1.clone()));
        let p3 = install(&good, "3.0.0").await.unwrap();
        assert_eq!(active(&c).unwrap(), Some(p3));
        assert_eq!(rollback(&good).unwrap(), "1.0.0");
        assert_eq!(active(&c).unwrap(), Some(p1));
        assert!(install(&good, "../x").await.is_err());
        assert!(install(&good, "..").await.is_err());
        assert!(
            install(&good, "1.0.0").await.is_err(),
            "an active or previous version is never reinstalled"
        );
    }

    #[tokio::test]
    async fn a_company_can_stay_on_its_own_version() {
        let dir = tempfile::tempdir().unwrap();
        let good = cfg(dir.path(), "fake:success");
        crate::front::add_account(&good, "a", "subscription").unwrap();
        crate::front::add_company(&good, "home", "a").unwrap();
        crate::front::add_company(&good, "test", "a").unwrap();
        let p1 = install(&good, "1.0.0").await.unwrap();
        let p2 = install(&good, "2.0.0").await.unwrap();
        pin(&good, "home", Some("1.0.0")).unwrap();
        let c = open(&good.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        assert_eq!(for_company(&c, "home").unwrap(), Some(p1));
        assert_eq!(
            for_company(&c, "test").unwrap(),
            Some(p2.clone()),
            "others follow the active one"
        );
        assert!(pin(&good, "home", Some("9.9.9")).is_err(), "only probed versions");
        assert!(pin(&good, "nope", Some("1.0.0")).is_err());
        pin(&good, "home", None).unwrap();
        assert_eq!(for_company(&c, "home").unwrap(), Some(p2));
    }
}
