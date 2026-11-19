//! Remote hosts (remote hosts design 2026-11-19): machines agents work on over SSH, first a Mac
//! with Xcode. An admin registers a host; an agent asks for one of its labels (`hosts:` in
//! AGENT.md). The worker probes every host and starts such an agent only while a host with the
//! label is reachable, not paused and has a free slot. The private key is the company secret
//! `HOST_KEY_<NAME>`, made on the server and never shown.

use std::collections::HashMap;

use anyhow::{Context, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::audit::Who;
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

/// Removes the host and its key secret.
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

#[derive(Default)]
struct BoardInner {
    health: HashMap<String, Health>,
    failures: HashMap<String, u32>,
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
        let n = g.failures.entry(host.to_owned()).or_default();
        *n += 1;
        if *n == 2 { Change::Lost } else { Change::None }
    }

    pub fn health(&self, host: &str) -> Health {
        self.lock().health.get(host).cloned().unwrap_or_default()
    }

    /// How many runs use the host now.
    pub fn in_use(&self, host: &str) -> u32 {
        count(&self.lock(), host)
    }

    /// Picks a usable host for every label and records it for `run_id`; `None` if one is missing.
    pub fn claim(&self, run_id: &str, hosts: &[Host], labels: &[String]) -> Option<Vec<(String, String)>> {
        let mut g = self.lock();
        let got = choose(&g, hosts, labels).ok()?;
        g.picks.insert(run_id.to_owned(), got.clone());
        Some(got)
    }

    /// The labels `claim` could not serve right now.
    pub fn missing(&self, hosts: &[Host], labels: &[String]) -> Vec<String> {
        choose(&self.lock(), hosts, labels).err().unwrap_or_default()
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

fn count(g: &BoardInner, host: &str) -> u32 {
    g.picks.values().filter(|p| p.iter().any(|(_, h)| h == host)).count() as u32
}

/// For every label a reachable, not paused, set-up host with room (least busy first, then by
/// name); a host already chosen for this run serves its other labels without counting twice.
/// `Err` lists the labels nothing can serve now.
fn choose(g: &BoardInner, hosts: &[Host], labels: &[String]) -> Result<Vec<(String, String)>, Vec<String>> {
    let mut got: Vec<(String, String)> = Vec::new();
    let mut missing = Vec::new();
    for l in labels {
        if let Some((_, h)) = got
            .iter()
            .find(|(_, h)| hosts.iter().any(|x| &x.name == h && x.has_label(l)))
        {
            got.push((l.clone(), h.clone()));
            continue;
        }
        let best = hosts
            .iter()
            .filter(|h| h.has_label(l) && !h.pending() && !h.paused)
            .filter(|h| g.health.get(&h.name).is_some_and(|x| x.ok == Some(true)))
            .map(|h| (count(g, &h.name), h))
            .filter(|(n, h)| *n < h.max_runs)
            .min_by(|(a, x), (b, y)| a.cmp(b).then(x.name.cmp(&y.name)));
        match best {
            Some((_, h)) => got.push((l.clone(), h.name.clone())),
            None => missing.push(l.clone()),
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
        b.record(h, true, None, 1);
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
        assert_eq!(b.claim("r1", &hosts, &want), None, "unknown health");
        up(&b, "mac");
        assert_eq!(b.claim("r1", &hosts, &want), Some(pick("mac")));
        assert_eq!(b.picked("r1"), pick("mac"));
        assert_eq!(b.claim("r2", &hosts, &want), None, "max_runs 1");
        b.release("r1");
        assert_eq!(b.in_use("mac"), 0);
        assert_eq!(b.claim("r2", &hosts, &want), Some(pick("mac")));
        b.release("r2");
        let paused = vec![Host {
            paused: true,
            ..host("mac", &["xcode"])
        }];
        assert_eq!(b.claim("r3", &paused, &want), None, "paused");
        let pending = vec![Host {
            target: None,
            ..host("mac", &["xcode"])
        }];
        assert_eq!(b.claim("r3", &pending, &want), None, "pending");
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
        assert_eq!(b.claim("r1", &hosts, &labels(&["xcode"])), Some(pick("a")));
        assert_eq!(b.claim("r2", &hosts, &labels(&["xcode"])), Some(pick("b")));
        assert_eq!(b.runs_on("a"), vec!["r1".to_string()]);
    }

    #[test]
    fn two_labels_on_one_host_count_once() {
        let b = Board::default();
        let hosts = vec![host("mac", &["xcode", "ios"])];
        up(&b, "mac");
        let got = b.claim("r1", &hosts, &labels(&["xcode", "ios"])).unwrap();
        assert_eq!(got, vec![("xcode".into(), "mac".into()), ("ios".into(), "mac".into())]);
        assert_eq!(b.in_use("mac"), 1);
    }

    #[test]
    fn missing_names_unserved_labels() {
        let b = Board::default();
        let hosts = vec![host("mac", &["xcode"])];
        up(&b, "mac");
        assert_eq!(b.missing(&hosts, &labels(&["xcode", "gpu"])), labels(&["gpu"]));
    }

    #[test]
    fn lost_on_second_failure_only() {
        let b = Board::default();
        assert_eq!(b.record("mac", false, Some("refused".into()), 1), Change::None);
        assert_eq!(b.record("mac", false, None, 2), Change::Lost);
        assert_eq!(b.record("mac", false, None, 3), Change::None);
        assert_eq!(b.record("mac", true, None, 4), Change::Back);
        assert_eq!(b.health("mac").last_ok_ms, Some(4));
        assert_eq!(b.record("mac", false, None, 5), Change::None);
        // One failure is no loss, but the host still counts as back (waiting runs may go).
        assert_eq!(b.record("mac", true, None, 6), Change::Back);
        assert_eq!(b.record("mac", false, None, 7), Change::None);
        let h = b.health("mac");
        assert_eq!((h.ok, h.checked_ms), (Some(false), Some(7)));
        b.forget("mac");
        assert_eq!(b.health("mac"), Health::default());
    }
}
