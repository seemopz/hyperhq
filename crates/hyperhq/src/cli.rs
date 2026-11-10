//! Pinned claude CLI versions (spec §6.10): a new version is installed next to the old one,
//! activated only after a probe run succeeds, and can be rolled back.

use std::process::Stdio;

use anyhow::{Context, bail};
use rusqlite::{Connection, OptionalExtension, params};
use tokio::io::AsyncWriteExt;

use crate::config::Config;
use crate::db::{INSTANCE_MIGRATIONS, now_ms, open};
use crate::stream::{StreamEvent, parse_line};

pub fn valid_version(v: &str) -> bool {
    v.len() <= 40
        && v.starts_with(|c: char| c.is_ascii_alphanumeric())
        && v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
}

/// True when `a` is a later version than `b`, comparing dot-separated parts numerically
/// (`2.1.10` > `2.1.9`); a non-numeric part (`1.0.0-beta`) compares as text.
pub fn newer(a: &str, b: &str) -> bool {
    let key = |v: &str| -> Vec<(u64, String)> {
        v.split('.')
            .map(|p| p.parse().map_or((0, p.to_owned()), |n| (n, String::new())))
            .collect()
    };
    key(a) > key(b)
}

/// Where npm and the CLI keep their files when run by the front: systemd hides `/home` from it.
fn cli_home(cfg: &Config) -> std::path::PathBuf {
    cfg.data_dir.join("cli-home")
}

fn with_cli_home(cmd: &mut tokio::process::Command, cfg: &Config) -> anyhow::Result<()> {
    let home = cli_home(cfg);
    std::fs::create_dir_all(&home)?;
    cmd.env("HOME", &home).env("npm_config_cache", home.join(".npm"));
    Ok(())
}

/// The newest published version, from `cli_latest`; `None` when checks are turned off.
pub async fn latest(cfg: &Config) -> anyhow::Result<Option<String>> {
    if cfg.cli_latest.trim().is_empty() {
        return Ok(None);
    }
    let mut cmd = tokio::process::Command::new("sh");
    cmd.args(["-c", &cfg.cli_latest])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    with_cli_home(&mut cmd, cfg)?;
    let out = tokio::time::timeout(std::time::Duration::from_secs(60), cmd.output())
        .await
        .context("version check timed out")??;
    if !out.status.success() {
        bail!(
            "version check failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(400)
                .collect::<String>()
        );
    }
    let v = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    anyhow::ensure!(valid_version(&v), "version check printed {v:?}, not a version");
    Ok(Some(v))
}

/// The file holding the credential of probe runs (a `claude setup-token` token or an API key).
pub fn probe_token_file(cfg: &Config) -> std::path::PathBuf {
    cfg.data_dir.join("cli-probe.token")
}

/// Stores the probe credential, readable by the front's OS user only.
pub fn set_probe_token(cfg: &Config, token: &str, actor: &str) -> anyhow::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let token = token.trim();
    anyhow::ensure!(
        !token.is_empty() && token.len() <= 1000 && !token.chars().any(char::is_whitespace),
        "the token must be one line without spaces"
    );
    let path = probe_token_file(cfg);
    std::fs::create_dir_all(&cfg.data_dir)?;
    let tmp = path.with_extension("new");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(token.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, &path)?;
    let c = open(&cfg.instance_db(), INSTANCE_MIGRATIONS)?;
    c.execute(
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'cli.token', 'probe', '{}')",
        params![now_ms(), actor],
    )?;
    Ok(())
}

/// The probe's credential as an environment variable: the caller's own one if set, else the stored token.
fn probe_credential(cfg: &Config) -> Option<(&'static str, String)> {
    const VARS: [&str; 2] = ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"];
    if VARS.iter().any(|v| std::env::var_os(v).is_some()) {
        return None;
    }
    let t = std::fs::read_to_string(probe_token_file(cfg)).ok()?.trim().to_owned();
    if t.is_empty() {
        return None;
    }
    Some((if t.starts_with("sk-ant-api") { VARS[1] } else { VARS[0] }, t))
}

/// The active CLI, if one was installed and probed.
pub fn active(c: &Connection) -> anyhow::Result<Option<String>> {
    Ok(
        c.query_row("SELECT path FROM cli_versions WHERE status='active'", [], |r| r.get(0))
            .optional()?,
    )
}

/// The active version's name, if one was installed and probed.
pub fn active_version(c: &Connection) -> anyhow::Result<Option<String>> {
    Ok(
        c.query_row("SELECT version FROM cli_versions WHERE status='active'", [], |r| {
            r.get(0)
        })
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
pub async fn probe(cfg: &Config, bin: &std::path::Path) -> anyhow::Result<()> {
    // Run in the install directory, never wherever the admin happens to stand.
    let cwd = bin
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(std::path::Path::new("/"));
    let mut cmd = tokio::process::Command::new(bin);
    cmd.current_dir(cwd)
        .args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--model",
            &cfg.cli_probe_model,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    with_cli_home(&mut cmd, cfg)?;
    if let Some((var, token)) = probe_credential(cfg) {
        cmd.env(var, token);
    }
    let mut child = cmd.spawn().with_context(|| format!("starting {}", bin.display()))?;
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
    probe(cfg, std::path::Path::new(&path)).await?;
    Ok(path)
}

/// Installs `version` with the configured installer, probes it, and activates it on success.
/// `actor` goes into the audit trail (`human:<id>` or `system:admin-cli`).
pub async fn install(cfg: &Config, version: &str, actor: &str) -> anyhow::Result<String> {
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
    let mut sh = tokio::process::Command::new("sh");
    sh.args(["-c", &cmd]).stdin(Stdio::null());
    with_cli_home(&mut sh, cfg)?;
    let st = sh.status().await?;
    if !st.success() {
        let _ = std::fs::remove_dir_all(&staging);
        bail!("installer failed ({st}): {cmd}");
    }
    // Workers run as other OS users; the front's umask (0007) would lock them out.
    let st = tokio::process::Command::new("chmod")
        .args(["-R", "u=rwX,go=rX"])
        .arg(&staging)
        .status()
        .await?;
    anyhow::ensure!(st.success(), "chmod of {} failed ({st})", staging.display());
    if let Some(parent) = dir.parent() {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755))?;
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&staging, &dir)?;
    let bin = dir.join("bin").join("claude");
    c.execute(
        "INSERT INTO cli_versions(version, path, status, installed_ms) VALUES(?1, ?2, 'candidate', ?3)
         ON CONFLICT(version) DO UPDATE SET path=?2, status='candidate', installed_ms=?3",
        params![version, bin.display().to_string(), now_ms()],
    )?;
    if let Err(e) = probe(cfg, &bin).await {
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
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'cli.activate', ?3, '{}')",
        params![now_ms(), actor, version],
    )?;
    tx.commit()?;
    Ok(bin.display().to_string())
}

/// Swaps the active and the most recent previous version.
pub fn rollback(cfg: &Config, actor: &str) -> anyhow::Result<String> {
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
        "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, ?2, 'cli.rollback', ?3, '{}')",
        params![now_ms(), actor, prev],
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
        let p1 = install(&good, "1.0.0", "test").await.unwrap();
        let c = open(&good.instance_db(), INSTANCE_MIGRATIONS).unwrap();
        assert_eq!(active(&c).unwrap(), Some(p1.clone()));
        // A version whose probe fails never becomes active.
        let bad = cfg(dir.path(), "fake:crash");
        assert!(install(&bad, "2.0.0", "test").await.is_err());
        assert_eq!(active(&c).unwrap(), Some(p1.clone()));
        let p3 = install(&good, "3.0.0", "test").await.unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            // Workers (other OS users) must be able to run what the front installed.
            let mode = std::fs::metadata(&p3).unwrap().permissions().mode();
            assert_eq!(mode & 0o005, 0o005, "others may read and run the CLI: {mode:o}");
        }
        assert_eq!(active(&c).unwrap(), Some(p3));
        assert_eq!(rollback(&good, "test").unwrap(), "1.0.0");
        assert_eq!(active(&c).unwrap(), Some(p1));
        assert!(install(&good, "../x", "test").await.is_err());
        assert!(install(&good, "..", "test").await.is_err());
        assert!(
            install(&good, "1.0.0", "test").await.is_err(),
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
        let p1 = install(&good, "1.0.0", "test").await.unwrap();
        let p2 = install(&good, "2.0.0", "test").await.unwrap();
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

    #[test]
    fn versions_compare_numerically() {
        assert!(newer("2.1.10", "2.1.9"));
        assert!(newer("2.2.0", "2.1.330"));
        assert!(!newer("2.1.319", "2.1.319"));
        assert!(!newer("1.9.9", "2.0.0"));
    }

    #[tokio::test]
    async fn the_latest_version_comes_from_the_configured_command() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path(), "fake:success");
        c.cli_latest = "echo 2.1.330".into();
        assert_eq!(latest(&c).await.unwrap().as_deref(), Some("2.1.330"));
        c.cli_latest = "echo 'not a version'".into();
        assert!(latest(&c).await.is_err());
        c.cli_latest = String::new();
        assert_eq!(latest(&c).await.unwrap(), None, "empty turns checks off");
    }

    #[test]
    fn the_probe_token_is_private_and_picks_its_variable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path(), "fake:success");
        assert!(set_probe_token(&c, "two words", "test").is_err());
        set_probe_token(&c, "sk-ant-oat01-abc\n", "test").unwrap();
        let mode = std::fs::metadata(probe_token_file(&c)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        if std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN").is_none() && std::env::var_os("ANTHROPIC_API_KEY").is_none() {
            assert_eq!(
                probe_credential(&c),
                Some(("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat01-abc".to_owned()))
            );
            set_probe_token(&c, "sk-ant-api03-xyz", "test").unwrap();
            assert_eq!(probe_credential(&c).unwrap().0, "ANTHROPIC_API_KEY");
        }
    }
}
