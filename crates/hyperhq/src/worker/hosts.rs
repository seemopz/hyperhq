//! Remote hosts (remote hosts design 2026-11-19): machines agents work on over SSH, first a Mac
//! with Xcode. An admin registers a host; an agent asks for one of its labels (`hosts:` in
//! AGENT.md). The worker probes every host and starts such an agent only while a host with the
//! label is reachable, not paused and has a free slot. The private key is the company secret
//! `HOST_KEY_<NAME>`, made on the server and never shown.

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
}
