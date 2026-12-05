//! Remote hosts (remote hosts design 2026-11-19): machines agents work on over SSH, first a Mac
//! with Xcode. An admin registers a host; an agent asks for one of its labels (`hosts:` in
//! AGENT.md). The worker probes every host and starts such an agent only while a host with the
//! label is reachable, not paused and has a free slot. The private key is the company secret
//! `HOST_KEY_<NAME>`, made on the server and never shown.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::audit::Who;
use super::scheduler::Scheduler;
use crate::db::now_ms;

fn default_port() -> u16 {
    22
}

fn default_max_runs() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub name: String,
    /// `user@host`; `None` while the host waits for its setup script.
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default = "default_port")]
    pub port: u16,
    /// The public half of `HOST_KEY_<NAME>`, to show the setup command again.
    #[serde(default)]
    pub public_key: Option<String>,
    /// The host's own public keys (`ssh-ed25519 AAAA…`), pinned.
    #[serde(default)]
    pub host_keys: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default = "default_max_runs")]
    pub max_runs: u32,
    #[serde(default)]
    pub paused: bool,
}

/// Host names and labels: a-z, 0-9 and -, up to 32 characters.
pub fn valid_label(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The secret holding a host's private key.
pub fn key_secret(name: &str) -> String {
    format!("HOST_KEY_{}", name.to_ascii_uppercase())
}

/// Whether `name` is (or would be) a remote host's key: made by "Add Mac", never set by hand.
pub fn is_key_secret(name: &str) -> bool {
    name.starts_with("HOST_KEY_")
}

impl Host {
    /// Made by "Add Mac" but the setup script's line not pasted yet: never probed, never picked.
    pub fn pending(&self) -> bool {
        self.target.is_none() || self.host_keys.is_empty()
    }

    /// A host's name counts as one of its labels.
    pub fn has_label(&self, l: &str) -> bool {
        self.name == l || self.labels.iter().any(|x| x == l)
    }
}

pub fn validate(h: &Host) -> anyhow::Result<()> {
    ensure!(
        valid_label(&h.name),
        "host names use a-z, 0-9 and -, up to 32 characters"
    );
    for l in &h.labels {
        ensure!(valid_label(l), "labels use a-z, 0-9 and -, up to 32 characters ({l:?})");
    }
    ensure!(h.max_runs >= 1, "a host needs room for at least one run");
    ensure!(h.port != 0, "the port is 1-65535");
    if let Some(t) = &h.target {
        let (user, host) = t.split_once('@').context("the address is user@host")?;
        let ok = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        };
        ensure!(
            ok(user) && ok(host) && !host.starts_with('-'),
            "the address is user@host"
        );
    }
    for k in &h.host_keys {
        let mut parts = k.split_whitespace();
        let (kind, key) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        ensure!(
            (kind.starts_with("ssh-") || kind.starts_with("ecdsa-")) && !key.is_empty() && parts.next().is_none(),
            "a host key is \"<type> <key>\", e.g. ssh-ed25519 AAAA…"
        );
    }
    Ok(())
}

pub fn save(c: &Connection, h: &Host) -> anyhow::Result<()> {
    validate(h)?;
    c.execute(
        "INSERT INTO hosts(name, config, updated_ms) VALUES(?1, ?2, ?3)
         ON CONFLICT(name) DO UPDATE SET config=?2, updated_ms=?3",
        params![h.name, serde_json::to_string(h)?, now_ms()],
    )?;
    Ok(())
}

pub fn get(c: &Connection, name: &str) -> anyhow::Result<Option<Host>> {
    let cfg: Option<String> = c
        .query_row("SELECT config FROM hosts WHERE name=?1", [name], |r| r.get(0))
        .optional()?;
    cfg.map(|s| serde_json::from_str(&s).context("damaged host"))
        .transpose()
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Host>> {
    let rows: Vec<String> = c
        .prepare("SELECT config FROM hosts ORDER BY name")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(rows.iter().filter_map(|s| serde_json::from_str(s).ok()).collect())
}

/// The hosts a task's earlier runs used, per label: (label, host).
pub fn bound(c: &Connection, task_id: &str) -> anyhow::Result<Vec<(String, String)>> {
    Ok(
        c.prepare("SELECT label, host FROM task_hosts WHERE task_id=?1 ORDER BY label")?
            .query_map([task_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?,
    )
}

/// Ties the task to the hosts a run of it got, so its next runs go there too.
pub fn bind(c: &Connection, task_id: &str, picks: &[(String, String)]) -> anyhow::Result<()> {
    for (label, host) in picks {
        c.execute(
            "INSERT INTO task_hosts(task_id, label, host) VALUES(?1, ?2, ?3)
             ON CONFLICT(task_id, label) DO UPDATE SET host=?3",
            params![task_id, label, host],
        )?;
    }
    Ok(())
}

/// Removes the host and its key secret (its task bindings go with it).
pub fn delete(c: &Connection, name: &str, who: Who) -> anyhow::Result<bool> {
    // A key left behind would no longer count as worker-only and could be granted to any run.
    super::secrets::delete(c, &key_secret(name), who)?;
    Ok(c.execute("DELETE FROM hosts WHERE name=?1", [name])? > 0)
}

/// What the last probes of a host found; kept in memory only.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Health {
    /// `None` until the first probe answered.
    pub ok: Option<bool>,
    pub checked_ms: Option<i64>,
    pub last_ok_ms: Option<i64>,
    pub error: Option<String>,
}

/// What a probe result changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    None,
    /// The second failed probe in a row: runs on the host are paused.
    Lost,
    /// Reachable again (or for the first time): waiting runs may start.
    Back,
}

/// A failure this soon after the first one in a row does not count again: saving a host starts a
/// round at once, which must not turn one outage into "lost" within milliseconds (rounds are 30 s).
const LOST_AFTER_MS: i64 = 20_000;

/// The failed probes in a row of one host.
struct Streak {
    first_ms: i64,
    lost: bool,
}

#[derive(Default)]
struct BoardInner {
    health: HashMap<String, Health>,
    failures: HashMap<String, Streak>,
    /// run id → (label, host) per label the run asked for.
    picks: HashMap<String, Vec<(String, String)>>,
}

/// Host health and which run uses which host, shared by the probe loop, the scheduler and the API.
#[derive(Default)]
pub struct Board {
    inner: std::sync::Mutex<BoardInner>,
}

impl Board {
    fn lock(&self) -> std::sync::MutexGuard<'_, BoardInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn record(&self, host: &str, ok: bool, error: Option<String>, now: i64) -> Change {
        let mut g = self.lock();
        let h = g.health.entry(host.to_owned()).or_default();
        let was_ok = h.ok == Some(true);
        h.ok = Some(ok);
        h.checked_ms = Some(now);
        if ok {
            h.last_ok_ms = Some(now);
            h.error = None;
            g.failures.remove(host);
            return if was_ok { Change::None } else { Change::Back };
        }
        h.error = error;
        let s = g.failures.entry(host.to_owned()).or_insert(Streak {
            first_ms: now,
            lost: false,
        });
        if s.lost || now - s.first_ms < LOST_AFTER_MS {
            return Change::None;
        }
        s.lost = true;
        Change::Lost
    }

    pub fn health(&self, host: &str) -> Health {
        self.lock().health.get(host).cloned().unwrap_or_default()
    }

    /// How many runs use the host now.
    pub fn in_use(&self, host: &str) -> u32 {
        count(&self.lock(), host)
    }

    /// Picks a usable host for every label and records it for `run_id`; `None` if one is missing.
    /// `bound`: (label, host) the run's task used before (`bound`); such a label waits for that host.
    pub fn claim(
        &self,
        run_id: &str,
        hosts: &[Host],
        labels: &[String],
        bound: &[(String, String)],
    ) -> Option<Vec<(String, String)>> {
        let mut g = self.lock();
        let got = choose(&g, hosts, labels, bound).ok()?;
        g.picks.insert(run_id.to_owned(), got.clone());
        Some(got)
    }

    /// The labels `claim` could not serve right now.
    pub fn missing(&self, hosts: &[Host], labels: &[String], bound: &[(String, String)]) -> Vec<String> {
        choose(&self.lock(), hosts, labels, bound).err().unwrap_or_default()
    }

    pub fn picked(&self, run_id: &str) -> Vec<(String, String)> {
        self.lock().picks.get(run_id).cloned().unwrap_or_default()
    }

    pub fn release(&self, run_id: &str) {
        self.lock().picks.remove(run_id);
    }

    /// The runs using `host`.
    pub fn runs_on(&self, host: &str) -> Vec<String> {
        let g = self.lock();
        let mut runs: Vec<String> = g
            .picks
            .iter()
            .filter(|(_, p)| p.iter().any(|(_, h)| h == host))
            .map(|(r, _)| r.clone())
            .collect();
        runs.sort();
        runs
    }

    /// Drops a deleted host's health; its runs keep their picks until they end.
    pub fn forget(&self, host: &str) {
        let mut g = self.lock();
        g.health.remove(host);
        g.failures.remove(host);
    }
}

/// Writes a run's (or a probe's) ssh files into `dir` (0700): `config` with one block per alias,
/// `known_hosts` with the pinned host keys, `key-<host>` (0600). `entries`: (alias, host, private
/// key). Returns the config's path (paths in it quoted: the data dir may contain spaces). The agent calls `ssh -F <config> <alias>`: OpenSSH finds
/// `~/.ssh` through the passwd home, not `$HOME`.
pub fn write_ssh_dir(dir: &Path, entries: &[(String, Host, String)]) -> anyhow::Result<PathBuf> {
    write_ssh_files(dir, dir, entries)
}

/// `write_ssh_dir`, but the files are written into `at` and name `dir`, where they are moved
/// to afterwards.
pub fn write_ssh_files(at: &Path, dir: &Path, entries: &[(String, Host, String)]) -> anyhow::Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(at)?;
    let write = |name: &str, text: &str| -> anyhow::Result<PathBuf> {
        let path = at.join(name);
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)?
            .write_all(text.as_bytes())?;
        Ok(path)
    };
    let (mut config, mut known, mut keyed) = (String::new(), String::new(), Vec::<&str>::new());
    let known_hosts = dir.join("known_hosts");
    for (alias, h, key) in entries {
        let target = h.target.as_deref().context("host is not set up yet")?;
        let (user, addr) = target.split_once('@').context("the address is user@host")?;
        let key_file = dir.join(format!("key-{}", h.name));
        if !keyed.contains(&h.name.as_str()) {
            keyed.push(&h.name);
            write(&format!("key-{}", h.name), &format!("{}\n", key.trim_end()))?;
            for k in &h.host_keys {
                known.push_str(&format!("{} {k}\n", h.name));
            }
        }
        config.push_str(&format!(
            "Host {alias}\n  HostName {addr}\n  User {user}\n  Port {}\n  IdentityFile \"{}\"\n  IdentitiesOnly yes\n  \
             HostKeyAlias {}\n  UserKnownHostsFile \"{}\"\n  StrictHostKeyChecking yes\n  BatchMode yes\n  \
             ConnectTimeout 10\n  ServerAliveInterval 15\n\n",
            h.port,
            key_file.display(),
            h.name,
            known_hosts.display()
        ));
    }
    write("known_hosts", &known)?;
    write("config", &config)?;
    Ok(dir.join("config"))
}

/// `ssh -F <cfg>` as the value of `GIT_SSH_COMMAND` (run by `sh`) and `RSYNC_RSH` (split by rsync,
/// which knows no backslash escapes). Both read `'…'"'"'…'` as one word with a `'` in it.
pub fn ssh_command(cfg: &Path) -> String {
    format!("ssh -F '{}'", cfg.display().to_string().replace('\'', "'\"'\"'"))
}

/// A fresh ed25519 key pair from the host's `ssh-keygen`, made in `tmp` (created 0700, removed
/// again whatever happens). Returns (private, public).
pub async fn generate_key(keygen: &Path, tmp: &Path, comment: &str) -> anyhow::Result<(String, String)> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(tmp)?;
    let made = async {
        let key = tmp.join("key");
        let out = tokio::process::Command::new(keygen)
            .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
            .arg(&key)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .with_context(|| format!("running {}", keygen.display()))?;
        ensure!(
            out.status.success(),
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        let private = tokio::fs::read_to_string(&key).await?;
        let public = tokio::fs::read_to_string(key.with_extension("pub")).await?;
        anyhow::Ok((private, public.trim().to_owned()))
    }
    .await;
    let _ = tokio::fs::remove_dir_all(tmp).await;
    made
}

/// Probes every set-up host once: `ssh -F <cfg> <name> true`, all at once, 15 s each.
pub async fn probe_round(sched: &Arc<Scheduler>, ssh: &Path) -> anyhow::Result<()> {
    let hosts: Vec<Host> = sched
        .db()
        .call(|c| list(c))
        .await?
        .into_iter()
        .filter(|h| !h.pending())
        .collect();
    if hosts.is_empty() {
        return Ok(());
    }
    let vault = sched.vault().cloned().context("no secrets vault")?;
    let names: Vec<String> = hosts.iter().map(|h| h.name.clone()).collect();
    // HyperHQ's own reads, every 30 s: not audited (like gate polls); a run's read is.
    // One unreadable key must not stop the probes of the others.
    let keys = sched
        .db()
        .call(move |c| {
            Ok(names
                .iter()
                .map(|n| match vault.read(c, &key_secret(n), Who::SYSTEM) {
                    Ok(Some(k)) => Ok(k),
                    Ok(None) => Err("its key secret is missing".to_owned()),
                    Err(e) => Err(format!("its key secret cannot be read: {e:#}")),
                })
                .collect::<Vec<_>>())
        })
        .await?;
    let now = now_ms();
    let mut entries = Vec::new();
    for (h, key) in hosts.into_iter().zip(keys) {
        match key {
            Ok(k) => entries.push((h.name.clone(), h, k)),
            Err(why) => {
                sched.hosts_board().record(&h.name, false, Some(why), now);
            }
        }
    }
    // Under the run-private root, which the worker empties at start should a round be cut off.
    let dir = sched.run_private_dir(&format!("probe-{}", crate::db::new_id()));
    let cfg = write_ssh_dir(&dir, &entries);
    let results = match &cfg {
        Ok(cfg) => {
            let mut set = tokio::task::JoinSet::new();
            for (name, ..) in &entries {
                let (ssh, cfg, name) = (ssh.to_owned(), cfg.clone(), name.clone());
                set.spawn(async move {
                    let r = probe(&ssh, &cfg, &name).await;
                    (name, r)
                });
            }
            set.join_all().await
        }
        // Without the files no host can be checked: they all count as failed, not as still fine.
        Err(e) => entries
            .iter()
            .map(|(name, ..)| (name.clone(), Err(format!("the probe's ssh files: {e:#}"))))
            .collect(),
    };
    let _ = tokio::fs::remove_dir_all(&dir).await;
    for (name, result) in results {
        let (ok, error) = match result {
            Ok(()) => (true, None),
            Err(e) => (false, Some(e)),
        };
        match sched.hosts_board().record(&name, ok, error, now_ms()) {
            Change::Lost => {
                let n = sched.stop_host_runs(&name).await;
                tracing::warn!(host = %name, runs = n, "remote host lost; its runs wait for it");
            }
            Change::Back => sched.poke(),
            Change::None => {}
        }
    }
    cfg.map(|_| ())
}

/// Probes every 30 s and whenever a host was saved; logs failures at most every 10 minutes.
pub async fn probe_loop(sched: Arc<Scheduler>) {
    let ssh = Path::new("ssh");
    let mut last_log: Option<tokio::time::Instant> = None;
    loop {
        if let Err(e) = probe_round(&sched, ssh).await
            && last_log.is_none_or(|t| t.elapsed() > Duration::from_secs(600))
        {
            tracing::warn!("remote host probe: {e:#}");
            last_log = Some(tokio::time::Instant::now());
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            _ = sched.hosts_changed.notified() => {}
        }
    }
}

/// One `ssh <name> true`; the error is the last line ssh printed (≤ 200 characters).
async fn probe(ssh: &Path, cfg: &Path, name: &str) -> Result<(), String> {
    let run = tokio::process::Command::new(ssh)
        .arg("-F")
        .arg(cfg)
        .args([name, "true"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(15), run).await {
        Err(_) => Err("no answer within 15 s".into()),
        Ok(Err(e)) => Err(format!("ssh did not start: {e}")),
        Ok(Ok(out)) if out.status.success() => Ok(()),
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let line = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("ssh failed");
            Err(line.trim().chars().take(200).collect())
        }
    }
}

/// An "ok" older than three probe rounds no longer counts: the probes themselves are stuck.
const STALE_MS: i64 = 90_000;

fn count(g: &BoardInner, host: &str) -> u32 {
    g.picks.values().filter(|p| p.iter().any(|(_, h)| h == host)).count() as u32
}

/// For every label a reachable, not paused, set-up host with room (least busy first, then by
/// name); a host already chosen for this run serves its other labels without counting twice.
/// A label in `bound` takes only that host while it still exists and carries the label.
/// `Err` lists what nothing can serve now: the label, or for a bound label its host.
fn choose(
    g: &BoardInner,
    hosts: &[Host],
    labels: &[String],
    bound: &[(String, String)],
) -> Result<Vec<(String, String)>, Vec<String>> {
    let mut got: Vec<(String, String)> = Vec::new();
    let mut missing = Vec::new();
    for l in labels {
        let tied = bound
            .iter()
            .find(|(bl, bh)| bl == l && hosts.iter().any(|x| &x.name == bh && x.has_label(l)))
            .map(|(_, bh)| bh);
        if let Some((_, h)) = got
            .iter()
            .find(|(_, h)| tied.is_none_or(|t| t == h) && hosts.iter().any(|x| &x.name == h && x.has_label(l)))
        {
            got.push((l.clone(), h.clone()));
            continue;
        }
        let best = hosts
            .iter()
            .filter(|h| h.has_label(l) && !h.pending() && !h.paused && tied.is_none_or(|t| t == &h.name))
            .filter(|h| {
                g.health
                    .get(&h.name)
                    .is_some_and(|x| x.ok == Some(true) && x.checked_ms.is_some_and(|t| t >= now_ms() - STALE_MS))
            })
            .map(|h| (count(g, &h.name), h))
            .filter(|(n, h)| *n < h.max_runs)
            .min_by(|(a, x), (b, y)| a.cmp(b).then(x.name.cmp(&y.name)));
        match best {
            Some((_, h)) => got.push((l.clone(), h.name.clone())),
            None => missing.push(tied.unwrap_or(l).clone()),
        }
    }
    if missing.is_empty() { Ok(got) } else { Err(missing) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};
    use crate::worker::secrets::Vault;

    pub(crate) fn host(name: &str, labels: &[&str]) -> Host {
        Host {
            name: name.into(),
            target: Some(format!("agent@{name}.ts.net")),
            port: 22,
            public_key: None,
            host_keys: vec!["ssh-ed25519 AAAAC3Nza".into()],
            labels: labels.iter().map(|s| s.to_string()).collect(),
            max_runs: 1,
            paused: false,
        }
    }

    #[test]
    fn validate_rejects_bad_names_and_labels() {
        assert!(validate(&host("mac-mini", &["xcode"])).is_ok());
        for bad in ["Mac", "", &"a".repeat(33)] {
            assert!(validate(&host(bad, &[])).is_err(), "{bad:?}");
        }
        assert!(validate(&host("mac", &["x_y"])).is_err());
        assert!(
            validate(&Host {
                max_runs: 0,
                ..host("mac", &[])
            })
            .is_err()
        );
        assert!(
            validate(&Host {
                port: 0,
                ..host("mac", &[])
            })
            .is_err(),
            "port 0"
        );
        assert!(
            validate(&Host {
                target: Some("mac".into()),
                ..host("mac", &[])
            })
            .is_err()
        );
        assert!(
            validate(&Host {
                host_keys: vec!["AAAA".into()],
                ..host("mac", &[])
            })
            .is_err()
        );
        assert!(
            validate(&Host {
                target: None,
                host_keys: vec![],
                ..host("mac", &[])
            })
            .is_ok()
        );
    }

    #[test]
    fn pending_until_target_and_host_keys() {
        assert!(
            Host {
                target: None,
                ..host("mac", &[])
            }
            .pending()
        );
        assert!(
            Host {
                host_keys: vec![],
                ..host("mac", &[])
            }
            .pending()
        );
        assert!(!host("mac", &[]).pending());
    }

    #[test]
    fn has_label_includes_name() {
        let h = host("mac", &["xcode"]);
        assert!(h.has_label("mac") && h.has_label("xcode") && !h.has_label("gpu"));
    }

    #[test]
    fn save_get_list_delete_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        vault.put(&c, "HOST_KEY_MAC", "key", Who::SYSTEM).unwrap();
        let h = host("mac", &["xcode"]);
        save(&c, &h).unwrap();
        assert_eq!(get(&c, "mac").unwrap(), Some(h));
        assert_eq!(list(&c).unwrap().len(), 1);
        assert!(delete(&c, "mac", Who::SYSTEM).unwrap());
        assert_eq!(get(&c, "mac").unwrap(), None);
        assert_eq!(vault.read(&c, "HOST_KEY_MAC", Who::SYSTEM).unwrap(), None);
        assert_eq!(key_secret("mac-mini"), "HOST_KEY_MAC-MINI");
    }

    fn up(b: &Board, h: &str) {
        b.record(h, true, None, now_ms());
    }

    #[test]
    fn stale_health_is_not_usable() {
        let b = Board::default();
        let hosts = vec![host("mac", &["xcode"])];
        // Probes stopped answering (a stuck round): an old "ok" must not start runs.
        b.record("mac", true, None, now_ms() - 10 * 60_000);
        assert_eq!(b.claim("r1", &hosts, &labels(&["xcode"]), &[]), None);
        assert_eq!(b.missing(&hosts, &labels(&["xcode"]), &[]), labels(&["xcode"]));
    }

    fn labels(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    fn pick(name: &str) -> Vec<(String, String)> {
        vec![("xcode".into(), name.into())]
    }

    #[test]
    fn claim_needs_reachable_unpaused_host_with_room() {
        let b = Board::default();
        let hosts = vec![host("mac", &["xcode"])];
        let want = labels(&["xcode"]);
        assert_eq!(b.claim("r1", &hosts, &want, &[]), None, "unknown health");
        up(&b, "mac");
        assert_eq!(b.claim("r1", &hosts, &want, &[]), Some(pick("mac")));
        assert_eq!(b.picked("r1"), pick("mac"));
        assert_eq!(b.claim("r2", &hosts, &want, &[]), None, "max_runs 1");
        b.release("r1");
        assert_eq!(b.in_use("mac"), 0);
        assert_eq!(b.claim("r2", &hosts, &want, &[]), Some(pick("mac")));
        b.release("r2");
        let paused = vec![Host {
            paused: true,
            ..host("mac", &["xcode"])
        }];
        assert_eq!(b.claim("r3", &paused, &want, &[]), None, "paused");
        let pending = vec![Host {
            target: None,
            ..host("mac", &["xcode"])
        }];
        assert_eq!(b.claim("r3", &pending, &want, &[]), None, "pending");
        assert!(b.picked("r3").is_empty());
    }

    #[test]
    fn claim_prefers_least_busy() {
        let b = Board::default();
        let hosts = vec![
            Host {
                max_runs: 2,
                ..host("a", &["xcode"])
            },
            Host {
                max_runs: 2,
                ..host("b", &["xcode"])
            },
        ];
        up(&b, "a");
        up(&b, "b");
        assert_eq!(b.claim("r1", &hosts, &labels(&["xcode"]), &[]), Some(pick("a")));
        assert_eq!(b.claim("r2", &hosts, &labels(&["xcode"]), &[]), Some(pick("b")));
        assert_eq!(b.runs_on("a"), vec!["r1".to_string()]);
    }

    #[test]
    fn two_labels_on_one_host_count_once() {
        let b = Board::default();
        let hosts = vec![host("mac", &["xcode", "ios"])];
        up(&b, "mac");
        let got = b.claim("r1", &hosts, &labels(&["xcode", "ios"]), &[]).unwrap();
        assert_eq!(got, vec![("xcode".into(), "mac".into()), ("ios".into(), "mac".into())]);
        assert_eq!(b.in_use("mac"), 1);
    }

    #[test]
    fn a_bound_label_waits_for_its_host() {
        let b = Board::default();
        let hosts = vec![host("a", &["xcode", "ios"]), host("b", &["xcode", "ios"])];
        up(&b, "a");
        up(&b, "b");
        let want = labels(&["xcode"]);
        let to_b = vec![("xcode".to_string(), "b".to_string())];
        // Unbound, "a" would win (same load, first by name).
        assert_eq!(b.claim("r1", &hosts, &want, &to_b), Some(pick("b")));
        assert_eq!(b.claim("r2", &hosts, &want, &to_b), None, "b is full: wait, not a");
        assert_eq!(
            b.missing(&hosts, &want, &to_b),
            labels(&["b"]),
            "names the host it waits for"
        );
        assert_eq!(
            b.claim("r3", &hosts, &want, &[]),
            Some(pick("a")),
            "unbound runs still use a"
        );
        b.release("r1");
        b.release("r3");
        // A bound host that is gone or lost the label no longer binds.
        let gone = vec![("xcode".to_string(), "c".to_string())];
        assert_eq!(b.claim("r4", &hosts, &want, &gone), Some(pick("a")));
        b.release("r4");
        let relabelled = vec![host("a", &["xcode"]), host("b", &["gpu"])];
        assert_eq!(b.claim("r5", &relabelled, &want, &to_b), Some(pick("a")));
        b.release("r5");
        // Another label's host is not reused for a label bound elsewhere.
        let ios_b = vec![("ios".to_string(), "b".to_string())];
        let got = b.claim("r6", &hosts, &labels(&["xcode", "ios"]), &ios_b).unwrap();
        assert_eq!(got, vec![("xcode".into(), "a".into()), ("ios".into(), "b".into())]);
    }

    #[test]
    fn bindings_follow_the_task_and_go_with_the_host() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        save(&c, &host("mac", &["xcode"])).unwrap();
        save(&c, &host("mini", &["xcode"])).unwrap();
        let t = crate::worker::store::insert_simple_task(&c, "t", "d", None).unwrap().id;
        bind(&c, &t, &pick("mac")).unwrap();
        bind(&c, &t, &pick("mini")).unwrap();
        assert_eq!(bound(&c, &t).unwrap(), pick("mini"), "a new pick replaces the old one");
        assert!(delete(&c, "mini", Who::SYSTEM).unwrap());
        assert!(bound(&c, &t).unwrap().is_empty());
    }

    #[test]
    fn missing_names_unserved_labels() {
        let b = Board::default();
        let hosts = vec![host("mac", &["xcode"])];
        up(&b, "mac");
        assert_eq!(b.missing(&hosts, &labels(&["xcode", "gpu"]), &[]), labels(&["gpu"]));
    }

    #[test]
    fn lost_on_second_failure_only() {
        let b = Board::default();
        let r = |n: i64| n * 30_000;
        assert_eq!(b.record("mac", false, Some("refused".into()), r(1)), Change::None);
        assert_eq!(b.record("mac", false, None, r(2)), Change::Lost);
        assert_eq!(b.record("mac", false, None, r(3)), Change::None);
        assert_eq!(b.record("mac", true, None, r(4)), Change::Back);
        assert_eq!(b.health("mac").last_ok_ms, Some(r(4)));
        assert_eq!(b.record("mac", false, None, r(5)), Change::None);
        // One failure is no loss, but the host still counts as back (waiting runs may go).
        assert_eq!(b.record("mac", true, None, r(6)), Change::Back);
        assert_eq!(b.record("mac", false, None, r(7)), Change::None);
        let h = b.health("mac");
        assert_eq!((h.ok, h.checked_ms), (Some(false), Some(r(7))));
        b.forget("mac");
        assert_eq!(b.health("mac"), Health::default());
    }

    #[test]
    fn failures_milliseconds_apart_are_not_lost() {
        // A save starts a round right after the regular one: both fail, yet only 5 ms apart.
        let b = Board::default();
        assert_eq!(b.record("mac", false, None, 1_000), Change::None);
        assert_eq!(b.record("mac", false, None, 1_005), Change::None);
        assert_eq!(b.record("mac", false, None, 1_000 + 30_000), Change::Lost);
    }

    #[test]
    fn ssh_config_paths_survive_spaces_and_quotes() {
        let ssh = Path::new("/usr/bin/ssh");
        if !ssh.exists() {
            eprintln!("skipped: no ssh");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("it's Application Support").join("ssh");
        let cfg = write_ssh_dir(&dir, &[("xcode".into(), host("mac", &[]), "K".into())]).unwrap();
        // `ssh -G` prints the config it would use without connecting.
        let out = std::process::Command::new(ssh)
            .arg("-G")
            .arg("-F")
            .arg(&cfg)
            .arg("xcode")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
        let want = |k: &str, f: &str| format!("{k} {}", dir.join(f).display()).to_lowercase();
        assert!(text.contains(&want("identityfile", "key-mac")), "{text}");
        assert!(text.contains(&want("userknownhostsfile", "known_hosts")), "{text}");
    }

    /// git runs `GIT_SSH_COMMAND` through `sh`; rsync splits `RSYNC_RSH` itself and knows no
    /// backslash escapes (GNU rsync on Linux, openrsync on macOS).
    #[test]
    fn ssh_command_survives_sh_and_rsync() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("it's  a ''data' \"dir\" $x").join("config");
        let ssh = tmp.path().join("ssh");
        std::fs::write(&ssh, "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"${0%/*}/args\"\nexit 1\n").unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", tmp.path().display(), std::env::var("PATH").unwrap());
        let command = ssh_command(&cfg);
        let want = format!("-F\n{}\nhost\n", cfg.display());
        let args = tmp.path().join("args");
        let seen = |run: &mut Command| {
            let _ = std::fs::remove_file(&args);
            run.env("PATH", &path).current_dir(tmp.path()).output().unwrap();
            std::fs::read_to_string(&args).unwrap_or_default()
        };
        let sh = seen(Command::new("sh").args(["-c", &format!("{command} host")]));
        assert_eq!(sh, want, "sh: {command}");
        if Command::new("rsync").arg("--version").output().is_err() {
            eprintln!("skipped: no rsync");
            return;
        }
        let rsync = seen(Command::new("rsync").args(["host:x", "."]).env("RSYNC_RSH", &command));
        assert!(rsync.starts_with(&want), "rsync: {command}\n{rsync}");
    }

    #[test]
    fn ssh_config_has_pinned_key_and_batch_mode() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("ssh");
        let mac = Host {
            target: Some("agent@mac.ts.net".into()),
            port: 2222,
            ..host("mac", &["xcode"])
        };
        let cfg = write_ssh_dir(&dir, &[("xcode".into(), mac, "PRIVATE".into())]).unwrap();
        let text = std::fs::read_to_string(&cfg).unwrap();
        for want in [
            "Host xcode\n",
            "HostName mac.ts.net",
            "User agent",
            "Port 2222",
            "HostKeyAlias mac",
            "IdentitiesOnly yes",
            "StrictHostKeyChecking yes",
            "BatchMode yes",
            "ConnectTimeout 10",
            "ServerAliveInterval 15",
        ] {
            assert!(text.contains(want), "{want:?} missing in\n{text}");
        }
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("key-mac")), 0o600);
        assert_eq!(std::fs::read_to_string(dir.join("key-mac")).unwrap(), "PRIVATE\n");
        assert_eq!(
            std::fs::read_to_string(dir.join("known_hosts")).unwrap(),
            "mac ssh-ed25519 AAAAC3Nza\n"
        );
    }

    #[tokio::test]
    async fn generate_key_returns_pair_and_cleans_up() {
        let keygen = Path::new("/usr/bin/ssh-keygen");
        if !keygen.exists() {
            eprintln!("skipped: no ssh-keygen");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (private, public) = generate_key(keygen, &tmp.path().join("kg"), "hyperhq-test-mac")
            .await
            .unwrap();
        assert!(
            public.starts_with("ssh-ed25519 ") && public.ends_with("hyperhq-test-mac"),
            "{public}"
        );
        assert!(private.contains("OPENSSH PRIVATE KEY"));
        assert!(!tmp.path().join("kg").exists());
    }
}
