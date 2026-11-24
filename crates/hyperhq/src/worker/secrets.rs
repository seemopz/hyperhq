//! Encrypted company secrets (spec §7, §9). XChaCha20-Poly1305 with a per-company key file; the
//! secret's name is bound to its ciphertext as associated data, so values cannot be swapped.

use std::collections::HashSet;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::Context;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::audit::{self, Who};
use crate::db::now_ms;

pub struct Vault {
    cipher: XChaCha20Poly1305,
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        && !name.starts_with('.')
}

#[derive(Debug, Clone, Serialize)]
pub struct SecretInfo {
    pub name: String,
    pub updated_ms: i64,
    pub updated_by: String,
}

impl Vault {
    /// Opens the key file, creating it (32 random bytes, mode 0600) on first use.
    pub fn open(key_path: &Path) -> anyhow::Result<Vault> {
        let key = match std::fs::read(key_path) {
            Ok(k) if k.len() == 32 => k,
            Ok(_) => anyhow::bail!("{} is not a 32-byte key", key_path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(dir) = key_path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let mut k = vec![0u8; 32];
                rand::fill(&mut k[..]);
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(key_path)
                    .with_context(|| format!("creating {}", key_path.display()))?;
                f.write_all(&k)?;
                k
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", key_path.display())),
        };
        let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| anyhow::anyhow!("bad key length"))?;
        Ok(Vault { cipher })
    }

    /// Encrypts `msg` with a fresh nonce; `aad` (the secret's name) is bound to the ciphertext.
    pub fn seal(&self, aad: &str, msg: &str) -> anyhow::Result<([u8; 24], Vec<u8>)> {
        let mut nonce = [0u8; 24];
        rand::fill(&mut nonce);
        let ct = self
            .cipher
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: msg.as_bytes(),
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("encryption failed"))?;
        Ok((nonce, ct))
    }

    pub fn unseal(&self, aad: &str, nonce: &[u8], ct: &[u8]) -> anyhow::Result<String> {
        let nonce: [u8; 24] = nonce
            .try_into()
            .map_err(|_| anyhow::anyhow!("secret {aad}: damaged nonce"))?;
        let plain = self
            .cipher
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: ct,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| anyhow::anyhow!("secret {aad} cannot be decrypted (wrong key or tampered)"))?;
        String::from_utf8(plain).context("secret is not UTF-8")
    }

    pub fn put(&self, c: &Connection, name: &str, value: &str, who: Who) -> anyhow::Result<()> {
        anyhow::ensure!(valid_name(name), "secret names use letters, digits and _ - . :");
        let (nonce, ct) = self.seal(name, value)?;
        c.execute(
            "INSERT INTO secrets(name, nonce, ciphertext, updated_ms, updated_by) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(name) DO UPDATE SET nonce=?2, ciphertext=?3, updated_ms=?4, updated_by=?5",
            params![name, &nonce[..], ct, now_ms(), format!("{}:{}", who.kind, who.id)],
        )?;
        audit::record(c, who, "secret.write", name, &serde_json::json!({}))?;
        Ok(())
    }

    /// Decrypts a secret and records who read it.
    pub fn read(&self, c: &Connection, name: &str, who: Who) -> anyhow::Result<Option<String>> {
        let row: Option<(Vec<u8>, Vec<u8>)> = c
            .query_row("SELECT nonce, ciphertext FROM secrets WHERE name=?1", [name], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((nonce, ct)) = row else { return Ok(None) };
        let plain = self.unseal(name, &nonce, &ct)?;
        // HyperHQ's own reads (the mirror every minute, gate polls every 10 s) would flood the log;
        // every read for a run or a person is recorded.
        if who != Who::SYSTEM {
            audit::record(c, who, "secret.read", name, &serde_json::json!({}))?;
        }
        Ok(Some(plain))
    }
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<SecretInfo>> {
    // Claude credentials have a page of their own (`credentials`).
    let mut st =
        c.prepare("SELECT name, updated_ms, updated_by FROM secrets WHERE name NOT LIKE 'claude:%' ORDER BY name")?;
    Ok(st
        .query_map([], |r| {
            Ok(SecretInfo {
                name: r.get(0)?,
                updated_ms: r.get(1)?,
                updated_by: r.get(2)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

pub fn delete(c: &Connection, name: &str, who: Who) -> anyhow::Result<bool> {
    let n = c.execute("DELETE FROM secrets WHERE name=?1", [name])?;
    // A later secret of the same name starts without grants.
    c.execute("DELETE FROM grants WHERE kind='secret' AND name=?1", [name])?;
    if n > 0 {
        audit::record(c, who, "secret.delete", name, &serde_json::json!({}))?;
    }
    Ok(n > 0)
}

/// Hard lock (spec §7): a secret that can merge is replaced by its merge-less twin for agents
/// without `may_merge`. The twin must exist; the merging one is never handed out instead.
pub const MERGE_SECRETS: &[(&str, &str)] = &[("GITHUB_TOKEN", "GITHUB_TOKEN_NO_MERGE")];

/// Secrets only HyperHQ itself uses (sending approved mail); no run ever receives them.
pub const WORKER_ONLY_SECRETS: &[&str] = &[
    "MAIL_SMTP_URL",
    "MAIL_FROM",
    "NEXTCLOUD_MIRROR_PASSWORD",
    super::credentials::LEGACY_FALLBACK,
];

/// Whether no run may receive `name` by listing it: the fixed worker-only secrets, the Claude
/// credentials (the worker hands a run exactly one, see `credentials`), every gate's token (an
/// agent holding it could approve its own requests at the gate) and remote hosts' keys.
pub fn worker_only(c: &Connection, name: &str) -> anyhow::Result<bool> {
    // A remote host's private key reaches only runs that picked that host (`hosts`).
    if WORKER_ONLY_SECRETS.contains(&name)
        || super::credentials::is_credential(name)
        || super::hosts::is_key_secret(name)
        || super::runners::is_password_secret(name)
    {
        return Ok(true);
    }
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM gates WHERE token_secret=?1)",
        [name],
        |r| r.get(0),
    )?)
}

/// The secret actually read when an agent asks for `name`.
pub fn locked_name(name: &str, may_merge: bool) -> &str {
    if may_merge {
        return name;
    }
    MERGE_SECRETS
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(name, |(_, twin)| twin)
}

/// Name/value pairs for a run's environment.
pub type EnvVars = Vec<(String, String)>;

/// Writes the listed secrets for one run as files in a fresh 0700 directory (mode 0600 each). Only
/// secrets in `granted` (org model §7: granted to the task's department or project) are handed
/// out; the CLI credential is not among them (the worker chooses it). Missing and ungranted
/// secrets are reported, not fatal.
pub fn materialize(
    vault: &Vault,
    c: &Connection,
    names: &[String],
    granted: &HashSet<String>,
    dir: &Path,
    who: Who,
    may_merge: bool,
) -> anyhow::Result<Vec<String>> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let mut missing = Vec::new();
    for name in names {
        if !granted.contains(name) || !valid_name(name) || worker_only(c, name)? {
            missing.push(name.clone());
            continue;
        }
        match vault.read(c, locked_name(name, may_merge), who)? {
            Some(v) => {
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(dir.join(name))?;
                f.write_all(v.as_bytes())?;
            }
            None => missing.push(name.clone()),
        }
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    #[test]
    fn host_keys_are_worker_only() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        assert!(worker_only(&c, "HOST_KEY_MAC").unwrap());
        assert!(!worker_only(&c, "HOSTKEY").unwrap());
    }

    #[test]
    fn secret_roundtrip_and_tamper_detected() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(&dir.path().join("secret.key")).unwrap();
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        vault.put(&c, "github:token", "ghp_abc", Who::SYSTEM).unwrap();
        vault.put(&c, "ssh:svc-ops", "KEY", Who::SYSTEM).unwrap();
        assert_eq!(
            vault.read(&c, "github:token", Who::SYSTEM).unwrap().as_deref(),
            Some("ghp_abc")
        );
        // Swapping ciphertexts between names fails: the name is authenticated.
        c.execute(
            "UPDATE secrets SET ciphertext=(SELECT ciphertext FROM secrets WHERE name='ssh:svc-ops'),
                                nonce=(SELECT nonce FROM secrets WHERE name='ssh:svc-ops') WHERE name='github:token'",
            [],
        )
        .unwrap();
        assert!(vault.read(&c, "github:token", Who::SYSTEM).is_err());
        // The key file persists and is private.
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("secret.key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            vault.read(&c, "ssh:svc-ops", Who::SYSTEM).unwrap().as_deref(),
            Some("KEY")
        );
        let other = Vault::open(&dir.path().join("other.key")).unwrap();
        assert!(
            other.read(&c, "ssh:svc-ops", Who::SYSTEM).is_err(),
            "another key cannot read it"
        );
        assert!(vault.put(&c, "../etc/passwd", "x", Who::SYSTEM).is_err());
    }

    #[test]
    fn materialize_writes_only_listed_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        vault.put(&c, "github:token", "ghp", Who::SYSTEM).unwrap();
        vault.put(&c, "mail:password", "pw", Who::SYSTEM).unwrap();
        vault
            .put(&c, "CLAUDE_CODE_OAUTH_TOKEN", "sk-oauth", Who::SYSTEM)
            .unwrap();
        let out = dir.path().join("run1");
        let names = vec![
            "github:token".to_owned(),
            "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
            "nope".to_owned(),
            "mail:password".to_owned(),
        ];
        // Listed by the agent but not granted: `mail:password`. The CLI credential is never handed
        // out by listing it, granted or not: the worker chooses it.
        let granted = HashSet::from([
            "github:token".to_owned(),
            "nope".to_owned(),
            "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
        ]);
        let run = Who {
            kind: "agent",
            id: "a1",
        };
        let missing = materialize(&vault, &c, &names, &granted, &out, run, true).unwrap();
        assert_eq!(missing, ["CLAUDE_CODE_OAUTH_TOKEN", "nope", "mail:password"]);
        assert!(!out.join("CLAUDE_CODE_OAUTH_TOKEN").exists());
        assert_eq!(std::fs::read_to_string(out.join("github:token")).unwrap(), "ghp");
        assert!(!out.join("mail:password").exists(), "ungranted secret not written");
        let reads: i64 = c
            .query_row("SELECT COUNT(*) FROM audit WHERE action='secret.read'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(reads, 1, "every access for a run is audited");
        vault.read(&c, "github:token", Who::SYSTEM).unwrap();
        let reads_after: i64 = c
            .query_row("SELECT COUNT(*) FROM audit WHERE action='secret.read'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(reads_after, 1, "HyperHQ's own polling reads are not");
    }

    #[test]
    fn agents_without_may_merge_get_the_merge_less_token() {
        let dir = tempfile::tempdir().unwrap();
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        vault.put(&c, "GITHUB_TOKEN", "can-merge", Who::SYSTEM).unwrap();
        let names = vec!["GITHUB_TOKEN".to_owned()];
        let granted = &HashSet::from(["GITHUB_TOKEN".to_owned(), "MAIL_SMTP_URL".to_owned()]);
        // No twin yet: the merging token is not handed out instead.
        let missing = materialize(&vault, &c, &names, granted, &dir.path().join("r1"), Who::SYSTEM, false).unwrap();
        assert_eq!(missing, names);
        vault.put(&c, "MAIL_SMTP_URL", "smtps://u:p@mail", Who::SYSTEM).unwrap();
        let smtp = vec!["MAIL_SMTP_URL".to_owned()];
        let missing = materialize(&vault, &c, &smtp, granted, &dir.path().join("r0"), Who::SYSTEM, true).unwrap();
        assert_eq!(missing, smtp, "the mail access never reaches a run");
        vault.put(&c, "GITHUB_TOKEN_NO_MERGE", "no-merge", Who::SYSTEM).unwrap();
        materialize(&vault, &c, &names, granted, &dir.path().join("r2"), Who::SYSTEM, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("r2/GITHUB_TOKEN")).unwrap(),
            "no-merge"
        );
        materialize(&vault, &c, &names, granted, &dir.path().join("r3"), Who::SYSTEM, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("r3/GITHUB_TOKEN")).unwrap(),
            "can-merge"
        );
    }
}
