//! Sign-in against LDAP (LLDAP), spec §14. A service account finds the person by uid or e-mail,
//! a bind with their password proves who they are, and their groups decide company roles. A local
//! user with the same e-mail keeps its user id (and with it inbox, tasks and history).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, ensure};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LdapConfig {
    /// `ldaps://lldap.example.org:6360`, or `ldap://…` with `starttls = true`.
    pub url: String,
    #[serde(default)]
    pub starttls: bool,
    /// Service account that may search people, e.g. `uid=guildhq,ou=people,dc=example,dc=org`.
    pub bind_dn: String,
    /// File holding the service account's password (readable by the front's user only).
    pub bind_password_file: PathBuf,
    /// Where people live, e.g. `ou=people,dc=example,dc=org`.
    pub base_dn: String,
    #[serde(default = "default_mail")]
    pub mail_attribute: String,
    #[serde(default = "default_name")]
    pub name_attribute: String,
    /// Members of this group are instance admins.
    #[serde(default)]
    pub admin_group: Option<String>,
    /// Group DN → company role. LDAP decides membership in every company named here.
    #[serde(default)]
    pub groups: Vec<GroupRole>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupRole {
    pub group: String,
    pub company: String,
    /// `viewer`, `member` or `admin`.
    pub role: String,
}

fn default_mail() -> String {
    "mail".into()
}

fn default_name() -> String {
    "displayName".into()
}

#[derive(Debug, Clone, PartialEq)]
pub struct DirUser {
    pub email: String,
    pub name: String,
    pub groups: Vec<String>,
}

const RANK: &[&str] = &["viewer", "member", "admin"];

/// What the groups mean: instance admin (if an admin group is set) and, for every company the
/// mapping names, the highest role or `None` (not a member).
pub fn roles(cfg: &LdapConfig, groups: &[String]) -> (Option<bool>, BTreeMap<String, Option<String>>) {
    let has = |g: &str| groups.iter().any(|x| x.eq_ignore_ascii_case(g));
    let mut out: BTreeMap<String, Option<String>> = BTreeMap::new();
    for m in &cfg.groups {
        let entry = out.entry(m.company.clone()).or_default();
        if has(&m.group) {
            let better = entry
                .as_deref()
                .is_none_or(|cur| RANK.iter().position(|r| *r == m.role) > RANK.iter().position(|r| *r == cur));
            if better {
                *entry = Some(m.role.clone());
            }
        }
    }
    (cfg.admin_group.as_deref().map(has), out)
}

/// Checks `login` (uid or e-mail) and `password`. `Ok(None)` means wrong credentials or no such
/// person; errors are directory trouble.
pub async fn authenticate(cfg: &LdapConfig, login: &str, password: &str) -> anyhow::Result<Option<DirUser>> {
    use ldap3::{LdapConnAsync, LdapConnSettings, Scope, SearchEntry, ldap_escape};
    // An empty password is an anonymous bind, which LDAP servers accept.
    if password.is_empty() || login.trim().is_empty() {
        return Ok(None);
    }
    let settings = LdapConnSettings::new()
        .set_starttls(cfg.starttls)
        .set_conn_timeout(Duration::from_secs(10));
    let (conn, mut ldap) = LdapConnAsync::with_settings(settings, &cfg.url)
        .await
        .context("connecting to LDAP")?;
    ldap3::drive!(conn);
    let service_pw = std::fs::read_to_string(&cfg.bind_password_file)
        .with_context(|| format!("reading {}", cfg.bind_password_file.display()))?;
    ldap.simple_bind(&cfg.bind_dn, service_pw.trim())
        .await?
        .success()
        .context("the LDAP service account cannot bind")?;
    let who = ldap_escape(login.trim());
    let filter = format!("(|(uid={who})({}={who}))", cfg.mail_attribute);
    let (entries, _) = ldap
        .search(
            &cfg.base_dn,
            Scope::Subtree,
            &filter,
            vec![cfg.mail_attribute.as_str(), cfg.name_attribute.as_str(), "memberOf"],
        )
        .await?
        .success()?;
    // Exactly one person, or nobody: an ambiguous login never signs anyone in.
    let [entry] = entries.as_slice() else {
        let _ = ldap.unbind().await;
        return Ok(None);
    };
    let e = SearchEntry::construct(entry.clone());
    let ok = ldap.simple_bind(&e.dn, password).await?.success().is_ok();
    let _ = ldap.unbind().await;
    if !ok {
        return Ok(None);
    }
    let first = |a: &str| e.attrs.get(a).and_then(|v| v.first()).cloned();
    let email = first(&cfg.mail_attribute).context("the LDAP entry has no e-mail")?;
    ensure!(email.contains('@'), "the LDAP e-mail {email:?} is not an address");
    Ok(Some(DirUser {
        name: first(&cfg.name_attribute).unwrap_or_else(|| email.clone()),
        email,
        groups: e.attrs.get("memberOf").cloned().unwrap_or_default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> LdapConfig {
        LdapConfig {
            url: "ldaps://ldap.example.org".into(),
            starttls: false,
            bind_dn: "uid=guildhq".into(),
            bind_password_file: "/dev/null".into(),
            base_dn: "ou=people".into(),
            mail_attribute: default_mail(),
            name_attribute: default_name(),
            admin_group: Some("cn=hq_admins,ou=groups".into()),
            groups: vec![
                GroupRole {
                    group: "cn=home,ou=groups".into(),
                    company: "home".into(),
                    role: "member".into(),
                },
                GroupRole {
                    group: "cn=home_admins,ou=groups".into(),
                    company: "home".into(),
                    role: "admin".into(),
                },
                GroupRole {
                    group: "cn=vakium,ou=groups".into(),
                    company: "vakium".into(),
                    role: "viewer".into(),
                },
            ],
        }
    }

    #[test]
    fn groups_map_to_the_highest_role_and_unlisted_means_not_a_member() {
        let (admin, map) = roles(&cfg(), &["CN=home_admins,ou=groups".into(), "cn=home,ou=groups".into()]);
        assert_eq!(admin, Some(false));
        assert_eq!(map["home"].as_deref(), Some("admin"));
        assert_eq!(map["vakium"], None, "LDAP removes them from vakium");
        let (admin, _) = roles(&cfg(), &["cn=hq_admins,ou=groups".into()]);
        assert_eq!(admin, Some(true));
    }

    #[tokio::test]
    async fn empty_passwords_never_reach_the_directory() {
        // The URL is unreachable: an empty password must answer before connecting.
        assert_eq!(authenticate(&cfg(), "ada", "").await.unwrap(), None);
    }
}
