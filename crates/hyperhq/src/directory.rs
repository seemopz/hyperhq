//! Keeps accounts in step with the directory: a person whose entry is gone can no longer sign in
//! or use a session, and gets access back when the entry returns.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, params};

use crate::db::now_ms;
use crate::front::FrontState;

const SYNC_EVERY: Duration = Duration::from_secs(3600);

/// Sets `directory_missing` for every linked account by whether its id is in `present`, ends the
/// sessions of those that went missing, and audits each change. Returns the ids of the changed
/// users. If `present` holds none of the linked ids nothing changes: that is more likely a broken
/// search (wrong base DN or id attribute, lost permissions) than everyone leaving. `disabled` is the admins' and never touched.
pub fn apply_presence(c: &Connection, present: &HashSet<String>) -> anyhow::Result<Vec<String>> {
    let tx = c.unchecked_transaction()?;
    let rows = tx
        .prepare(
            "SELECT id, directory_id, directory_missing FROM users WHERE directory=1 AND directory_id IS NOT NULL",
        )?
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if !rows.is_empty() && !rows.iter().any(|(_, dir_id, _)| present.contains(dir_id)) {
        tracing::warn!("the directory lists none of the linked accounts; leaving all as they are");
        return Ok(vec![]);
    }
    let mut changed = vec![];
    for (id, dir_id, was_missing) in rows {
        let missing = !present.contains(&dir_id);
        if missing == was_missing {
            continue;
        }
        tx.execute(
            "UPDATE users SET directory_missing=?2 WHERE id=?1",
            params![id, missing],
        )?;
        if missing {
            tx.execute("DELETE FROM sessions WHERE user_id=?1", [&id])?;
        }
        let action = if missing {
            "user.directory_missing"
        } else {
            "user.directory_back"
        };
        tx.execute(
            "INSERT INTO instance_audit(ts_ms, actor, action, target, detail) VALUES(?1, 'system:directory', ?2, ?3, '{}')",
            params![now_ms(), action, id],
        )?;
        changed.push(id);
    }
    tx.commit()?;
    Ok(changed)
}

/// Compares accounts with the directory at start and then hourly. A directory error changes
/// nothing.
pub async fn sync_loop(st: Arc<FrontState>) {
    let Some(cfg) = st.cfg.ldap.clone() else { return };
    loop {
        match crate::ldap::present_ids(&cfg).await {
            Ok(present) => match st.db.call(move |c| apply_presence(c, &present)).await {
                Ok(changed) if !changed.is_empty() => {
                    tracing::info!(count = changed.len(), "directory presence changed")
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("directory presence update: {e:#}"),
            },
            Err(e) => tracing::warn!("directory presence check: {e:#}"),
        }
        tokio::time::sleep(SYNC_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Login, directory_user, login_record, session_user};
    use crate::db::{INSTANCE_MIGRATIONS, open_memory};

    fn ids(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// A directory user and a live session token.
    fn person(c: &Connection, id: &str) -> (String, String) {
        let du = crate::ldap::DirUser {
            id: id.into(),
            uid: id.replace('-', ""),
            email: format!("{id}@example.org"),
            name: id.into(),
            groups: vec![],
        };
        let u = directory_user(c, &du, None).unwrap().unwrap();
        let Login::Ok { token, .. } = login_record(c, id, Some(u.clone())).unwrap() else {
            panic!()
        };
        (u.id, token)
    }

    fn flag(c: &Connection, id: &str, col: &str) -> bool {
        c.query_row(&format!("SELECT {col} FROM users WHERE id=?1"), [id], |r| r.get(0))
            .unwrap()
    }

    fn audits(c: &Connection, action: &str) -> i64 {
        c.query_row(
            "SELECT COUNT(*) FROM instance_audit WHERE action=?1 AND actor='system:directory'",
            [action],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn missing_entries_are_disabled_and_come_back() {
        let c = open_memory(INSTANCE_MIGRATIONS).unwrap();
        let (u1, t1) = person(&c, "u-1");
        let (u2, _t2) = person(&c, "u-2");
        assert_eq!(apply_presence(&c, &ids(&["u-1"])).unwrap(), vec![u2.clone()]);
        assert!(flag(&c, &u2, "directory_missing"));
        assert!(!flag(&c, &u1, "directory_missing"));
        let sessions = |u: &str| -> i64 {
            c.query_row("SELECT COUNT(*) FROM sessions WHERE user_id=?1", [u], |r| r.get(0))
                .unwrap()
        };
        assert_eq!((sessions(&u2), sessions(&u1)), (0, 1));
        assert!(session_user(&c, &t1).unwrap().is_some());
        assert_eq!(audits(&c, "user.directory_missing"), 1);
        assert!(
            apply_presence(&c, &ids(&["u-1"])).unwrap().is_empty(),
            "no change, no audit"
        );
        assert_eq!(audits(&c, "user.directory_missing"), 1);

        assert_eq!(apply_presence(&c, &ids(&["u-1", "u-2"])).unwrap(), vec![u2.clone()]);
        assert!(!flag(&c, &u2, "directory_missing"));
        assert_eq!(audits(&c, "user.directory_back"), 1);
    }

    #[test]
    fn nothing_changes_when_the_directory_returns_nobody() {
        let c = open_memory(INSTANCE_MIGRATIONS).unwrap();
        let (u1, t1) = person(&c, "u-1");
        assert!(apply_presence(&c, &HashSet::new()).unwrap().is_empty());
        assert!(!flag(&c, &u1, "directory_missing"));
        assert!(session_user(&c, &t1).unwrap().is_some());
        assert_eq!(audits(&c, "user.directory_missing"), 0);
    }

    #[test]
    fn admin_disabled_stays_disabled() {
        let c = open_memory(INSTANCE_MIGRATIONS).unwrap();
        let (u1, _) = person(&c, "u-1");
        person(&c, "u-2");
        c.execute("UPDATE users SET disabled=1 WHERE id=?1", [&u1]).unwrap();
        apply_presence(&c, &ids(&["u-1", "u-2"])).unwrap();
        assert!(flag(&c, &u1, "disabled"));
        apply_presence(&c, &ids(&["u-2"])).unwrap();
        apply_presence(&c, &ids(&["u-1", "u-2"])).unwrap();
        assert!(
            flag(&c, &u1, "disabled"),
            "going missing and back leaves the admin's disable"
        );
    }

    #[test]
    fn local_accounts_are_never_touched() {
        let c = open_memory(INSTANCE_MIGRATIONS).unwrap();
        let local = crate::auth::add_user(&c, "loc", "loc@example.org", "Loc", "correct horse battery", false).unwrap();
        person(&c, "u-1");
        assert!(
            apply_presence(&c, &ids(&["other"])).unwrap().is_empty(),
            "no linked id found: nothing changes"
        );
        let (u2, _) = person(&c, "u-2");
        assert_eq!(
            apply_presence(&c, &ids(&["u-1"])).unwrap(),
            vec![u2],
            "a partial overlap does"
        );
        assert!(!flag(&c, &local.id, "directory_missing"));
    }

    #[test]
    fn an_account_turned_local_is_not_touched_even_with_a_directory_id() {
        let c = open_memory(INSTANCE_MIGRATIONS).unwrap();
        let (u1, t1) = person(&c, "u-1");
        person(&c, "u-2");
        c.execute("UPDATE users SET directory=0 WHERE id=?1", [&u1]).unwrap();
        assert!(apply_presence(&c, &ids(&["u-2"])).unwrap().is_empty());
        assert!(!flag(&c, &u1, "directory_missing"));
        assert!(session_user(&c, &t1).unwrap().is_some());
    }
}
