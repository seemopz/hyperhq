//! Sign-in against LDAP (LLDAP), spec §14. A service account finds the person by uid (or by the
//! stable id an account is linked to), a bind with their password proves who they are, and their
//! groups decide company roles.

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
    /// Service account that may search people, e.g. `uid=hyperhq,ou=people,dc=example,dc=org`.
    pub bind_dn: String,
    /// File holding the service account's password (readable by the front's user only).
    pub bind_password_file: PathBuf,
    /// Where people live, e.g. `ou=people,dc=example,dc=org`.
    pub base_dn: String,
    /// The login name a person types.
    #[serde(default = "default_uid")]
    pub uid_attribute: String,
    /// The entry's stable id, which survives renames; accounts are linked by it.
    #[serde(default = "default_id")]
    pub id_attribute: String,
    #[serde(default = "default_mail")]
    pub mail_attribute: String,
    #[serde(default = "default_name")]
    pub name_attribute: String,
    /// Members of this group are instance admins.
    #[serde(default)]
    pub admin_group: Option<String>,
    /// Group DN → company role. LDAP decides membership in the company.
    #[serde(default)]
    pub groups: Vec<GroupRole>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupRole {
    pub group: String,
    /// `member` or `admin`.
    pub role: String,
}

fn default_uid() -> String {
    "uid".into()
}

fn default_id() -> String {
    "entryUUID".into()
}

fn default_mail() -> String {
    "mail".into()
}

fn default_name() -> String {
    "displayName".into()
}

#[derive(Debug, Clone, PartialEq)]
pub struct DirUser {
    /// The stable id (`id_attribute`).
    pub id: String,
    /// The login name (`uid_attribute`), as the directory has it.
    pub uid: String,
    pub email: String,
    pub name: String,
    pub groups: Vec<String>,
}

const RANK: &[&str] = &["member", "admin"];

/// What the groups mean: instance admin (if an admin group is set) and the highest company role,
/// or `None` (not a member).
pub fn roles(cfg: &LdapConfig, groups: &[String]) -> (Option<bool>, Option<String>) {
    let has = |g: &str| groups.iter().any(|x| x.eq_ignore_ascii_case(g));
    let role = cfg
        .groups
        .iter()
        .filter(|m| has(&m.group))
        .max_by_key(|m| RANK.iter().position(|r| *r == m.role))
        .map(|m| m.role.clone());
    (cfg.admin_group.as_deref().map(has), role)
}

/// Which entry a sign-in names.
#[derive(Debug, Clone, Copy)]
pub enum Who<'a> {
    /// A typed login, matched against `uid_attribute`.
    Uid(&'a str),
    /// The stable id a linked account stores, matched against `id_attribute`.
    Id(&'a str),
}

/// Connects and binds as the service account.
async fn service_connection(cfg: &LdapConfig) -> anyhow::Result<ldap3::Ldap> {
    use ldap3::{LdapConnAsync, LdapConnSettings};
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
    Ok(ldap)
}

/// The stable ids of every person under `base_dn`.
pub async fn present_ids(cfg: &LdapConfig) -> anyhow::Result<std::collections::HashSet<String>> {
    use ldap3::adapters::{Adapter, EntriesOnly, PagedResults};
    use ldap3::{Scope, SearchEntry};
    let mut ldap = service_connection(cfg).await?;
    // Paged, so a server's size limit (e.g. 1000 entries) does not fail the search.
    let adapters: Vec<Box<dyn Adapter<_, _>>> = vec![Box::new(EntriesOnly::new()), Box::new(PagedResults::new(500))];
    let mut stream = ldap
        .streaming_search_with(
            adapters,
            &cfg.base_dn,
            Scope::Subtree,
            &format!("({}=*)", cfg.id_attribute),
            vec![cfg.id_attribute.as_str()],
        )
        .await?;
    let mut entries = vec![];
    while let Some(e) = stream.next().await? {
        entries.push(e);
    }
    stream.finish().await.success()?;
    let _ = ldap.unbind().await;
    Ok(entries
        .into_iter()
        .filter_map(|e| {
            SearchEntry::construct(e)
                .attrs
                .remove(&cfg.id_attribute)?
                .into_iter()
                .next()
        })
        .collect())
}

/// Checks `who` and `password`. `Ok(None)` means wrong credentials or no such person; errors are
/// directory trouble.
pub async fn authenticate(cfg: &LdapConfig, who: Who<'_>, password: &str) -> anyhow::Result<Option<DirUser>> {
    // An empty password is an anonymous bind, which LDAP servers accept.
    if password.is_empty() || value_of(cfg, who).1.is_empty() {
        return Ok(None);
    }
    let mut ldap = service_connection(cfg).await?;
    let Some(e) = find(&mut ldap, cfg, who).await? else {
        let _ = ldap.unbind().await;
        return Ok(None);
    };
    let ok = ldap.simple_bind(&e.dn, password).await?.success().is_ok();
    let _ = ldap.unbind().await;
    if !ok {
        return Ok(None);
    }
    dir_user(cfg, &e).map(Some)
}

/// The entry with this stable id, read with the service account (no password: for a person who
/// acts without signing in, such as from Telegram). `Ok(None)`: the directory no longer has them.
pub async fn lookup(cfg: &LdapConfig, id: &str) -> anyhow::Result<Option<DirUser>> {
    if id.trim().is_empty() {
        return Ok(None);
    }
    let mut ldap = service_connection(cfg).await?;
    let e = find(&mut ldap, cfg, Who::Id(id)).await;
    let _ = ldap.unbind().await;
    e?.map(|e| dir_user(cfg, &e)).transpose()
}

fn value_of<'a>(cfg: &'a LdapConfig, who: Who<'a>) -> (&'a str, &'a str) {
    match who {
        Who::Uid(v) => (&cfg.uid_attribute, v.trim()),
        Who::Id(v) => (&cfg.id_attribute, v.trim()),
    }
}

/// The one entry `who` names, or `None` for nobody or several.
async fn find(ldap: &mut ldap3::Ldap, cfg: &LdapConfig, who: Who<'_>) -> anyhow::Result<Option<ldap3::SearchEntry>> {
    use ldap3::{Scope, SearchEntry, ldap_escape};
    let (attr, value) = value_of(cfg, who);
    let filter = format!("({attr}={})", ldap_escape(value));
    let (entries, _) = ldap
        .search(
            &cfg.base_dn,
            Scope::Subtree,
            &filter,
            vec![
                cfg.id_attribute.as_str(),
                cfg.uid_attribute.as_str(),
                cfg.mail_attribute.as_str(),
                cfg.name_attribute.as_str(),
                "cn",
                "memberOf",
            ],
        )
        .await?
        .success()?;
    // Exactly one person, or nobody: an ambiguous login never signs anyone in.
    let [entry] = entries.as_slice() else {
        return Ok(None);
    };
    Ok(Some(SearchEntry::construct(entry.clone())))
}

fn dir_user(cfg: &LdapConfig, e: &ldap3::SearchEntry) -> anyhow::Result<DirUser> {
    let first = |a: &str| e.attrs.get(a).and_then(|v| v.first()).cloned();
    let id =
        first(&cfg.id_attribute).with_context(|| format!("the LDAP entry {} has no {}", e.dn, cfg.id_attribute))?;
    ensure!(
        !id.trim().is_empty(),
        "the LDAP entry {} has an empty {}",
        e.dn,
        cfg.id_attribute
    );
    let uid =
        first(&cfg.uid_attribute).with_context(|| format!("the LDAP entry {} has no {}", e.dn, cfg.uid_attribute))?;
    let email = first(&cfg.mail_attribute).context("the LDAP entry has no e-mail")?;
    ensure!(email.contains('@'), "the LDAP e-mail {email:?} is not an address");
    Ok(DirUser {
        id,
        uid,
        // LLDAP keeps the display name in `cn` too (Authelia's LLDAP defaults read it there).
        name: first(&cfg.name_attribute)
            .or_else(|| first("cn"))
            .unwrap_or_else(|| email.clone()),
        email,
        groups: e.attrs.get("memberOf").cloned().unwrap_or_default(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn cfg() -> LdapConfig {
        LdapConfig {
            url: "ldaps://ldap.example.org".into(),
            starttls: false,
            bind_dn: "uid=hyperhq".into(),
            bind_password_file: "/dev/null".into(),
            base_dn: "ou=people".into(),
            uid_attribute: default_uid(),
            id_attribute: default_id(),
            mail_attribute: default_mail(),
            name_attribute: default_name(),
            admin_group: Some("cn=hq_admins,ou=groups".into()),
            groups: vec![
                GroupRole {
                    group: "cn=home,ou=groups".into(),
                    role: "member".into(),
                },
                GroupRole {
                    group: "cn=home_admins,ou=groups".into(),
                    role: "admin".into(),
                },
            ],
        }
    }

    #[test]
    fn groups_map_to_the_highest_role_and_unlisted_means_not_a_member() {
        let (admin, role) = roles(&cfg(), &["CN=home_admins,ou=groups".into(), "cn=home,ou=groups".into()]);
        assert_eq!((admin, role.as_deref()), (Some(false), Some("admin")));
        let (_, role) = roles(&cfg(), &["cn=home,ou=groups".into()]);
        assert_eq!(role.as_deref(), Some("member"));
        let (_, role) = roles(&cfg(), &["cn=other,ou=groups".into()]);
        assert_eq!(role, None, "unlisted groups: LDAP removes them from the company");
        let (admin, _) = roles(&cfg(), &["cn=hq_admins,ou=groups".into()]);
        assert_eq!(admin, Some(true));
    }

    /// A directory that speaks just enough LDAP (BER) for a sign-in: simple binds, a search that
    /// answers with every person an equality filter on `uid`, `entryUUID` or `mail` names, and
    /// unbind.
    pub(crate) mod fake {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        pub struct Person {
            pub dn: &'static str,
            /// `entryUUID`; empty means the entry has none.
            pub id: &'static str,
            pub uid: &'static str,
            pub mail: &'static str,
            pub name: &'static str,
            pub password: &'static str,
            pub groups: &'static [&'static str],
        }

        fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
            let mut v = vec![tag];
            match content.len() {
                n if n < 0x80 => v.push(n as u8),
                n if n < 0x100 => v.extend([0x81, n as u8]),
                n => v.extend([0x82, (n >> 8) as u8, n as u8]),
            }
            v.extend_from_slice(content);
            v
        }

        /// (tag, content, rest) of the first element of `b`.
        fn take(b: &[u8]) -> (u8, &[u8], &[u8]) {
            let (len, head) = match b[1] {
                n if n < 0x80 => (n as usize, 2),
                n => {
                    let k = (n & 0x7f) as usize;
                    (b[2..2 + k].iter().fold(0usize, |a, x| (a << 8) | *x as usize), 2 + k)
                }
            };
            (b[0], &b[head..head + len], &b[head + len..])
        }

        fn result(id: &[u8], op: u8, code: u8) -> Vec<u8> {
            let body = [tlv(0x0a, &[code]), tlv(0x04, b""), tlv(0x04, b"")].concat();
            tlv(0x30, &[tlv(0x02, id), tlv(op, &body)].concat())
        }

        async fn read_message(s: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
            let mut head = [0u8; 2];
            s.read_exact(&mut head).await.ok()?;
            let mut len_bytes = Vec::new();
            let len = if head[1] < 0x80 {
                head[1] as usize
            } else {
                len_bytes = vec![0u8; (head[1] & 0x7f) as usize];
                s.read_exact(&mut len_bytes).await.ok()?;
                len_bytes.iter().fold(0usize, |a, x| (a << 8) | *x as usize)
            };
            let mut body = vec![0u8; len];
            s.read_exact(&mut body).await.ok()?;
            Some([&head[..], &len_bytes, &body].concat())
        }

        /// Serves until the test ends; returns the `ldap://` URL.
        pub async fn serve(service: (&'static str, &'static str), people: Vec<Person>) -> String {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ldap://127.0.0.1:{}", l.local_addr().unwrap().port());
            let people = std::sync::Arc::new(people);
            tokio::spawn(async move {
                while let Ok((mut s, _)) = l.accept().await {
                    let people = people.clone();
                    tokio::spawn(async move {
                        while let Some(msg) = read_message(&mut s).await {
                            let (_, inner, _) = take(&msg);
                            let (_, id, rest) = take(inner);
                            let (op, body, _) = take(rest);
                            let out = match op {
                                0x60 => {
                                    let (_, _version, r) = take(body);
                                    let (_, name, r) = take(r);
                                    let (_, pw, _) = take(r);
                                    let ok = (name == service.0.as_bytes() && pw == service.1.as_bytes())
                                        || people
                                            .iter()
                                            .any(|p| name == p.dn.as_bytes() && pw == p.password.as_bytes());
                                    result(id, 0x61, if ok { 0 } else { 49 })
                                }
                                0x63 => {
                                    // An equality filter `(attr=value)` anywhere in the request.
                                    let has = |attr: &str, v: &str| {
                                        let f =
                                            tlv(0xa3, &[tlv(0x04, attr.as_bytes()), tlv(0x04, v.as_bytes())].concat());
                                        !v.is_empty() && body.windows(f.len()).any(|w| w == f)
                                    };
                                    // A presence filter `(entryUUID=*)` names every entry that has one.
                                    let present =
                                        body.windows(11).any(|w| w == [&[0x87, 9][..], b"entryUUID"].concat());
                                    let mut out = Vec::new();
                                    for p in people.iter().filter(|p| {
                                        (present && !p.id.is_empty())
                                            || has("uid", p.uid)
                                            || has("entryUUID", p.id)
                                            || has("mail", p.mail)
                                    }) {
                                        let attr = |k: &str, vs: &[&str]| {
                                            let set: Vec<u8> =
                                                vs.iter().flat_map(|v| tlv(0x04, v.as_bytes())).collect();
                                            tlv(0x30, &[tlv(0x04, k.as_bytes()), tlv(0x31, &set)].concat())
                                        };
                                        // As LLDAP answers per Authelia's guide: the name in `cn`.
                                        let uuid: &[&str] = if p.id.is_empty() { &[] } else { &[p.id] };
                                        let attrs = [
                                            attr("entryUUID", uuid),
                                            attr("uid", &[p.uid]),
                                            attr("mail", &[p.mail]),
                                            attr("cn", &[p.name]),
                                            attr("memberOf", p.groups),
                                        ]
                                        .concat();
                                        let entry =
                                            tlv(0x64, &[tlv(0x04, p.dn.as_bytes()), tlv(0x30, &attrs)].concat());
                                        out.extend(tlv(0x30, &[tlv(0x02, id), entry].concat()));
                                    }
                                    out.extend(result(id, 0x65, 0));
                                    out
                                }
                                _ => break, // unbind or anything else ends the session
                            };
                            if s.write_all(&out).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });
            url
        }
    }

    const ADA_ID: &str = "5f1c0e2a-7b3d-4e8f-9a01-0000000000ad";

    #[tokio::test]
    async fn sign_in_against_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let pw_file = dir.path().join("svc");
        std::fs::write(&pw_file, "svc-secret\n").unwrap();
        let ada = fake::Person {
            dn: "uid=ada,ou=people",
            id: ADA_ID,
            uid: "ada",
            mail: "ada@example.org",
            name: "Ada Lovelace",
            password: "right one",
            groups: &["cn=home_admins,ou=groups"],
        };
        let other = |dn, id, uid| fake::Person {
            dn,
            id,
            uid,
            mail: "x@example.org",
            name: "Other",
            password: "pw",
            groups: &[],
        };
        let url = fake::serve(
            ("uid=hyperhq", "svc-secret"),
            vec![
                ada,
                // Two entries with one uid (different branches): `bob` is ambiguous.
                other("uid=bob,ou=a", "id-bob-a", "bob"),
                other("uid=bob,ou=b", "id-bob-b", "bob"),
                other("uid=noid,ou=people", "", "noid"),
                other("uid=blank,ou=people", " ", "blank"),
            ],
        )
        .await;
        let c = LdapConfig {
            url: url.clone(),
            bind_password_file: pw_file.clone(),
            ..cfg()
        };
        let by_uid = authenticate(&c, Who::Uid("ada"), "right one").await.unwrap().unwrap();
        assert_eq!(
            by_uid,
            DirUser {
                id: ADA_ID.into(),
                uid: "ada".into(),
                email: "ada@example.org".into(),
                name: "Ada Lovelace".into(),
                groups: vec!["cn=home_admins,ou=groups".into()]
            }
        );
        assert_eq!(roles(&c, &by_uid.groups).1.as_deref(), Some("admin"));
        assert_eq!(
            authenticate(&c, Who::Id(ADA_ID), "right one").await.unwrap(),
            Some(by_uid)
        );
        assert_eq!(
            authenticate(&c, Who::Uid("ada@example.org"), "right one")
                .await
                .unwrap(),
            None,
            "e-mail is no login"
        );
        assert_eq!(
            authenticate(&c, Who::Uid("ada"), "wrong").await.unwrap(),
            None,
            "wrong password"
        );
        assert_eq!(
            authenticate(&c, Who::Id(ADA_ID), "wrong").await.unwrap(),
            None,
            "wrong password"
        );
        assert_eq!(
            authenticate(&c, Who::Uid("nobody"), "pw").await.unwrap(),
            None,
            "unknown person"
        );
        assert_eq!(
            authenticate(&c, Who::Id("no-such-id"), "pw").await.unwrap(),
            None,
            "unknown id"
        );
        assert_eq!(
            authenticate(&c, Who::Uid("bob"), "pw").await.unwrap(),
            None,
            "ambiguous: matches two people"
        );
        assert!(
            authenticate(&c, Who::Uid("noid"), "pw").await.is_err(),
            "an entry without the id attribute is an error"
        );
        let blank = authenticate(&c, Who::Uid("blank"), "pw").await;
        assert!(
            blank
                .as_ref()
                .is_err_and(|e| e.to_string().contains("uid=blank,ou=people")),
            "an empty id is an error naming the entry: {blank:?}"
        );
        std::fs::write(&pw_file, "not the service password").unwrap();
        assert!(
            authenticate(&c, Who::Uid("ada"), "right one").await.is_err(),
            "a broken service account is an error, not a refusal"
        );
    }

    #[tokio::test]
    async fn present_ids_lists_every_person_with_an_id() {
        let dir = tempfile::tempdir().unwrap();
        let pw_file = dir.path().join("svc");
        std::fs::write(&pw_file, "svc-secret\n").unwrap();
        let p = |dn, id, uid| fake::Person {
            dn,
            id,
            uid,
            mail: "x@example.org",
            name: "X",
            password: "pw",
            groups: &[],
        };
        let url = fake::serve(
            ("uid=hyperhq", "svc-secret"),
            vec![
                p("uid=a,ou=people", "id-a", "a"),
                p("uid=b,ou=people", "id-b", "b"),
                p("uid=c,ou=people", "", "c"),
            ],
        )
        .await;
        let c = LdapConfig {
            url,
            bind_password_file: pw_file,
            ..cfg()
        };
        let got = present_ids(&c).await.unwrap();
        assert_eq!(got, ["id-a", "id-b"].iter().map(|s| s.to_string()).collect());
    }

    #[tokio::test]
    async fn empty_passwords_never_reach_the_directory() {
        // The URL is unreachable: an empty password must answer before connecting.
        assert_eq!(authenticate(&cfg(), Who::Uid("ada"), "").await.unwrap(), None);
    }
}
