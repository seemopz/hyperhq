//! Passwords, session tokens and login throttling for local users (spec §14).

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::db::{new_id, now_ms};

pub const SESSION_COOKIE: &str = "hyperhq_session";
pub const SESSION_TTL_MS: i64 = 30 * 24 * 3_600_000;
/// Sessions of directory (LDAP) users end after this and are not extended, so a person removed
/// in LDAP loses access within a working day.
pub const DIRECTORY_SESSION_MS: i64 = 12 * 3_600_000;
pub const MAX_FAILURES: i64 = 5;
pub const FAILURE_WINDOW_MS: i64 = 15 * 60_000;

/// Verified against when the username is unknown, so both cases cost the same time.
const DUMMY_HASH: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$Xx2VFLNNe4IJFl0w/ZUpYUKQHhRPGQRXmpQ6LcHIzFE";

pub fn hash_password(pw: &str) -> anyhow::Result<String> {
    Ok(Argon2::default()
        .hash_password(pw.as_bytes())
        .map_err(|e| anyhow::anyhow!("hashing: {e}"))?
        .to_string())
}

pub fn verify_password(hash: &str, pw: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
}

pub fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A new random token and its hash. Only the hash is stored.
pub fn new_token() -> (String, String) {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let hash = sha256_hex(&token);
    (token, hash)
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct User {
    pub id: String,
    pub username: String,
    pub email: String,
    pub name: String,
    pub instance_admin: bool,
}

/// The columns `user_row` reads, in its order.
const USER_COLUMNS: &str = "id,username,email,name,instance_admin";

fn user_row(r: &rusqlite::Row) -> rusqlite::Result<User> {
    Ok(User {
        id: r.get(0)?,
        username: r.get(1)?,
        email: r.get(2)?,
        name: r.get(3)?,
        instance_admin: r.get(4)?,
    })
}

/// The username in its stored form (trimmed, lowercase), or the rule it breaks.
pub fn valid_username(raw: &str) -> anyhow::Result<String> {
    let name = raw.trim().to_lowercase();
    let ok = (1..=32).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.chars().all(username_char);
    anyhow::ensure!(
        ok,
        "a username has 1 to 32 characters (a-z, 0-9, '.', '_', '-') and starts with a letter"
    );
    Ok(name)
}

fn username_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')
}

fn username_taken(c: &Connection, username: &str) -> anyhow::Result<bool> {
    Ok(
        c.query_row("SELECT 1 FROM users WHERE username=?1", [username], |_| Ok(()))
            .optional()?
            .is_some(),
    )
}

/// `raw` made a valid username (invalid characters dropped, a leading letter ensured), with
/// `-2`, `-3`, … appended until no one has it.
fn free_username(c: &Connection, raw: &str) -> anyhow::Result<String> {
    let mut base: String = raw.to_lowercase().chars().filter(|&ch| username_char(ch)).collect();
    if !base.starts_with(|ch: char| ch.is_ascii_lowercase()) {
        base.insert(0, 'u');
    }
    base.truncate(26); // room for a suffix within 32 characters
    let mut name = base.clone();
    for n in 2.. {
        if !username_taken(c, &name)? {
            break;
        }
        name = format!("{base}-{n}");
    }
    Ok(name)
}

pub fn add_user(
    c: &Connection,
    username: &str,
    email: &str,
    name: &str,
    password: &str,
    instance_admin: bool,
) -> anyhow::Result<User> {
    let username = valid_username(username)?;
    let email = email.trim();
    if !email.contains('@') || name.trim().is_empty() {
        anyhow::bail!("a valid e-mail and a name are required");
    }
    check_new_password(password)?;
    anyhow::ensure!(!username_taken(c, &username)?, "the username {username} is taken");
    let u = User {
        id: new_id(),
        username,
        email: email.into(),
        name: name.trim().into(),
        instance_admin,
    };
    c.execute(
        "INSERT INTO users(id,username,email,name,password_hash,instance_admin,created_ms) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            u.id,
            u.username,
            u.email,
            u.name,
            hash_password(password)?,
            instance_admin,
            now_ms()
        ],
    )?;
    Ok(u)
}

/// Gives the user a new username (sessions stay); returns the stored form.
pub fn rename_user(c: &Connection, user_id: &str, raw: &str) -> anyhow::Result<String> {
    let name = valid_username(raw)?;
    let directory: bool = c
        .query_row("SELECT directory FROM users WHERE id=?1", [user_id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("no such user"))?;
    anyhow::ensure!(!directory, "this person's username follows the directory");
    let other: Option<String> = c
        .query_row("SELECT id FROM users WHERE username=?1", [&name], |r| r.get(0))
        .optional()?;
    anyhow::ensure!(other.is_none_or(|id| id == user_id), "username \"{name}\" is taken");
    c.execute("UPDATE users SET username=?2 WHERE id=?1", params![user_id, name])?;
    Ok(name)
}

pub fn check_new_password(password: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        password.chars().count() >= 12,
        "the password must have at least 12 characters"
    );
    Ok(())
}

/// Stores a new local password (`hash` from `hash_password`) and ends every session of the user
/// except the one whose token is `keep`. People who sign in through the directory have no local
/// password to change.
pub fn set_password_hash(c: &Connection, user_id: &str, hash: &str, keep: Option<&str>) -> anyhow::Result<()> {
    let directory: bool = c
        .query_row("SELECT directory FROM users WHERE id=?1", [user_id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("no such user"))?;
    anyhow::ensure!(
        !directory,
        "this person signs in through the directory; change the password there"
    );
    c.execute("UPDATE users SET password_hash=?2 WHERE id=?1", params![user_id, hash])?;
    c.execute(
        "DELETE FROM sessions WHERE user_id=?1 AND token_hash IS NOT ?2",
        params![user_id, keep.map(sha256_hex)],
    )?;
    Ok(())
}

pub enum Login {
    Ok { user: User, token: String },
    Invalid,
    Throttled,
}

/// The user for a person the directory (LDAP) vouched for: the existing directory user with this
/// e-mail (keeping its id), or a new one without a usable password. `None` if that user is
/// disabled, or if a local user has the e-mail and no instance admin linked it to the directory.
pub fn directory_user(
    c: &Connection,
    email: &str,
    name: &str,
    instance_admin: Option<bool>,
) -> anyhow::Result<Option<User>> {
    let name = if name.trim().is_empty() { email } else { name };
    let existing: Option<(String, bool, bool)> = c
        .query_row(
            "SELECT id, disabled, directory FROM users WHERE email=?1",
            [email],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let id = match existing {
        Some((id, false, true)) => {
            c.execute("UPDATE users SET name=?2 WHERE id=?1", params![id, name])?;
            id
        }
        // Disabled, or a local account no instance admin linked to the directory.
        Some(_) => return Ok(None),
        // Nobody can log in locally with this password: it is random and never shown.
        None => {
            // shortcut: named after the e-mail, not the directory uid, until accounts link by directory id.
            let local_part = email.split('@').next().unwrap_or_default();
            let id = add_user(c, &free_username(c, local_part)?, email, name, &new_token().0, false)?.id;
            c.execute("UPDATE users SET directory=1 WHERE id=?1", [&id])?;
            id
        }
    };
    if let Some(admin) = instance_admin {
        c.execute("UPDATE users SET instance_admin=?2 WHERE id=?1", params![id, admin])?;
    }
    Ok(c.query_row(
        &format!("SELECT {USER_COLUMNS} FROM users WHERE id=?1"),
        [&id],
        user_row,
    )
    .optional()?)
}

/// The account a login names, as read for step 2.
pub enum Account {
    Local {
        user: User,
        hash: String,
        disabled: bool,
    },
    Directory {
        user: User,
        directory_id: Option<String>,
        disabled: bool,
    },
    Unknown,
}

pub enum Lookup {
    Throttled,
    Found(Account),
}

/// The name failed logins are counted under. The directory matches names loosely (it drops
/// invisible characters and folds look-alikes), so every spelling must land on one count: only
/// plain ASCII is kept, and anything else collapses into it.
pub fn throttle_key(login: &str) -> String {
    login
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_graphic())
        .collect()
}

/// Step 1 of a login (fast, needs the database). Counts the attempt as failed right away, in the
/// same step as the check, so parallel attempts cannot all pass it; a success clears the count.
pub fn login_lookup(c: &Connection, login: &str) -> anyhow::Result<Lookup> {
    let now = now_ms();
    let failures: i64 = c.query_row(
        "SELECT COUNT(*) FROM login_failures WHERE email=?1 AND ts_ms>?2",
        params![throttle_key(login), now - FAILURE_WINDOW_MS],
        |r| r.get(0),
    )?;
    if failures >= MAX_FAILURES {
        return Ok(Lookup::Throttled);
    }
    c.execute(
        "INSERT INTO login_failures(email, ts_ms) VALUES(?1, ?2)",
        params![throttle_key(login), now],
    )?;
    let Ok(username) = valid_username(login) else {
        return Ok(Lookup::Found(Account::Unknown));
    };
    let account = c
        .query_row(
            &format!(
                "SELECT {USER_COLUMNS},password_hash,disabled,directory,directory_id FROM users WHERE username=?1"
            ),
            [username],
            |r| {
                let (user, disabled) = (user_row(r)?, r.get(6)?);
                Ok(if r.get(7)? {
                    Account::Directory {
                        user,
                        directory_id: r.get(8)?,
                        disabled,
                    }
                } else {
                    Account::Local {
                        user,
                        hash: r.get(5)?,
                        disabled,
                    }
                })
            },
        )
        .optional()?;
    Ok(Lookup::Found(account.unwrap_or(Account::Unknown)))
}

/// Step 2 (slow on purpose, needs no database): the user if the password is right. Only local
/// accounts have a password here; the rest cost the same time and never pass.
pub fn login_check(account: Account, password: &str) -> Option<User> {
    match account {
        Account::Local { user, hash, disabled } => (verify_password(&hash, password) && !disabled).then_some(user),
        Account::Directory { .. } | Account::Unknown => {
            verify_password(DUMMY_HASH, password);
            None
        }
    }
}

fn session_ttl(c: &Connection, user: &str) -> anyhow::Result<i64> {
    let directory: bool = c.query_row("SELECT directory FROM users WHERE id=?1", [user], |r| r.get(0))?;
    Ok(if directory {
        DIRECTORY_SESSION_MS
    } else {
        SESSION_TTL_MS
    })
}

/// Step 3 (fast, needs the database): open a session (clearing the failures), or leave the
/// attempt counted.
pub fn login_record(c: &Connection, login: &str, user: Option<User>) -> anyhow::Result<Login> {
    let now = now_ms();
    let Some(user) = user else {
        c.execute("DELETE FROM login_failures WHERE ts_ms < ?1", [now - FAILURE_WINDOW_MS])?;
        return Ok(Login::Invalid);
    };
    c.execute("DELETE FROM login_failures WHERE email=?1", [throttle_key(login)])?;
    // Expired sessions of anyone go too; nothing else ever removes them.
    c.execute("DELETE FROM sessions WHERE expires_ms < ?1", [now])?;
    let (token, hash) = new_token();
    c.execute(
        "INSERT INTO sessions(token_hash,user_id,expires_ms,last_seen_ms) VALUES(?1,?2,?3,?4)",
        params![hash, user.id, now + session_ttl(c, &user.id)?, now],
    )?;
    Ok(Login::Ok { user, token })
}

/// All three steps on one connection (tests and tools; the front splits them so argon2 never
/// runs while the database is locked).
pub fn login(c: &Connection, login: &str, password: &str) -> anyhow::Result<Login> {
    match login_lookup(c, login)? {
        Lookup::Throttled => Ok(Login::Throttled),
        Lookup::Found(account) => login_record(c, login, login_check(account, password)),
    }
}

/// The user behind a session token, if the session is live and the user enabled (and, for a
/// directory user, still in the directory). Slides expiry
/// at most once an hour.
pub fn session_user(c: &Connection, token: &str) -> anyhow::Result<Option<User>> {
    let now = now_ms();
    let hash = sha256_hex(token);
    let row = c
        .query_row(
            "SELECT u.id,u.username,u.email,u.name,u.instance_admin,s.last_seen_ms,u.directory FROM sessions s JOIN users u ON u.id=s.user_id
             WHERE s.token_hash=?1 AND s.expires_ms>?2 AND u.disabled=0 AND u.directory_missing=0",
            params![hash, now],
            |r| Ok((user_row(r)?, r.get::<_, i64>(5)?, r.get::<_, bool>(6)?)),
        )
        .optional()?;
    let Some((user, last_seen, directory)) = row else {
        return Ok(None);
    };
    if now - last_seen > 3_600_000 && !directory {
        c.execute(
            "UPDATE sessions SET last_seen_ms=?2, expires_ms=?3 WHERE token_hash=?1",
            params![hash, now, now + SESSION_TTL_MS],
        )?;
    }
    Ok(Some(user))
}

pub fn logout(c: &Connection, token: &str) -> anyhow::Result<()> {
    c.execute("DELETE FROM sessions WHERE token_hash=?1", [sha256_hex(token)])?;
    Ok(())
}

/// Reads one cookie value from a `Cookie` header.
pub fn cookie<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header
        .split(';')
        .map(str::trim)
        .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('='))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{INSTANCE_MIGRATIONS, open_memory};

    fn db() -> Connection {
        open_memory(INSTANCE_MIGRATIONS).unwrap()
    }

    #[test]
    fn dummy_hash_is_valid_phc() {
        assert!(PasswordHash::new(DUMMY_HASH).is_ok());
    }

    #[test]
    fn login_and_session() {
        let c = db();
        let u = add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", true).unwrap();
        let Login::Ok { token, .. } = login(&c, "ADA", "correct horse battery").unwrap() else {
            panic!()
        };
        assert_eq!(session_user(&c, &token).unwrap(), Some(u));
        logout(&c, &token).unwrap();
        assert_eq!(session_user(&c, &token).unwrap(), None);
    }

    #[test]
    fn renaming_keeps_sessions_and_moves_the_login() {
        let c = db();
        let pw = "correct horse battery";
        let u = add_user(&c, "ada", "ada@example.org", "Ada", pw, false).unwrap();
        add_user(&c, "bea", "bea@example.org", "Bea", pw, false).unwrap();
        let Login::Ok { token, .. } = login(&c, "ada", pw).unwrap() else {
            panic!()
        };
        assert_eq!(rename_user(&c, &u.id, "Lovelace").unwrap(), "lovelace");
        assert_eq!(session_user(&c, &token).unwrap().unwrap().username, "lovelace");
        assert!(matches!(login(&c, "ada", pw).unwrap(), Login::Invalid));
        assert!(matches!(login(&c, "lovelace", pw).unwrap(), Login::Ok { .. }));
        let e = rename_user(&c, &u.id, "bea").unwrap_err().to_string();
        assert_eq!(e, "username \"bea\" is taken");
        assert!(rename_user(&c, &u.id, "1bad").is_err());
        c.execute("UPDATE users SET directory=1 WHERE id=?1", [&u.id]).unwrap();
        let e = rename_user(&c, &u.id, "other").unwrap_err().to_string();
        assert_eq!(e, "this person's username follows the directory");
    }

    #[test]
    fn throttled_after_five_failures() {
        let c = db();
        add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
        for _ in 0..5 {
            assert!(matches!(login(&c, "ada", "wrong").unwrap(), Login::Invalid));
        }
        assert!(matches!(
            login(&c, "ada", "correct horse battery").unwrap(),
            Login::Throttled
        ));
    }

    #[test]
    fn parallel_attempts_count_before_their_passwords_are_checked() {
        let c = db();
        add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
        // Ten attempts at once: every lookup happens before any password check finishes.
        let passed = (0..10)
            .filter(|_| matches!(login_lookup(&c, "ada").unwrap(), Lookup::Found(_)))
            .count();
        assert_eq!(passed, MAX_FAILURES as usize);
        // A success clears the count.
        c.execute("DELETE FROM login_failures", []).unwrap();
        assert!(matches!(
            login(&c, "ada", "correct horse battery").unwrap(),
            Login::Ok { .. }
        ));
        let left: i64 = c
            .query_row("SELECT COUNT(*) FROM login_failures", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn invisible_characters_share_one_failure_count() {
        let c = db();
        let spellings = [
            "ada",
            "a\u{00AD}da",
            "a\u{200B}da",
            "ADA ",
            "\u{FEFF}ada",
            "a\u{2060}da",
        ];
        let passed = spellings
            .iter()
            .filter(|s| matches!(login_lookup(&c, s).unwrap(), Lookup::Found(_)))
            .count();
        assert_eq!(passed, MAX_FAILURES as usize, "six spellings, one count");
    }

    #[test]
    fn disabled_and_unknown_users_cannot_log_in() {
        let c = db();
        add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
        c.execute("UPDATE users SET disabled=1", []).unwrap();
        assert!(matches!(
            login(&c, "ada", "correct horse battery").unwrap(),
            Login::Invalid
        ));
        assert!(matches!(login(&c, "bob", "whatever").unwrap(), Login::Invalid));
    }

    #[test]
    fn expired_session_rejected() {
        let c = db();
        add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
        let Login::Ok { token, .. } = login(&c, "ada", "correct horse battery").unwrap() else {
            panic!()
        };
        c.execute("UPDATE sessions SET expires_ms=1", []).unwrap();
        assert_eq!(session_user(&c, &token).unwrap(), None);
    }

    #[test]
    fn weak_input_rejected() {
        let c = db();
        assert!(add_user(&c, "ada", "ada@example.org", "Ada", "short", false).is_err());
        assert!(add_user(&c, "ada", "nope", "Ada", "correct horse battery", false).is_err());
        assert!(add_user(&c, "1ada", "ada@example.org", "Ada", "correct horse battery", false).is_err());
    }

    #[test]
    fn cookie_parsing() {
        assert_eq!(cookie("a=1; hyperhq_session=abc; b=2", SESSION_COOKIE), Some("abc"));
        assert_eq!(cookie("hyperhq_sessionx=abc", SESSION_COOKIE), None);
    }

    #[test]
    fn directory_people_keep_their_local_id_and_disabled_stays_out() {
        let c = db();
        let local = add_user(&c, "ada", "ada@example.org", "Ada", "a long password", false).unwrap();
        // Not linked yet: the directory cannot take over the local account.
        assert!(
            directory_user(&c, "ada@example.org", "Mallory", Some(true))
                .unwrap()
                .is_none()
        );
        c.execute("UPDATE users SET directory=1 WHERE id=?1", [&local.id])
            .unwrap();
        let u = directory_user(&c, "ada@example.org", "Ada Lovelace", Some(true))
            .unwrap()
            .unwrap();
        assert_eq!(
            (u.id.as_str(), u.name.as_str(), u.instance_admin),
            (local.id.as_str(), "Ada Lovelace", true)
        );
        let fresh = directory_user(&c, "bob@example.org", " ", None).unwrap().unwrap();
        assert_eq!(
            (fresh.name.as_str(), fresh.instance_admin),
            ("bob@example.org", false),
            "an empty name falls back"
        );
        c.execute("UPDATE users SET disabled=1 WHERE id=?1", [&fresh.id])
            .unwrap();
        assert!(directory_user(&c, "bob@example.org", "Bob", None).unwrap().is_none());
    }

    #[test]
    fn directory_users_get_a_free_username_from_the_e_mail() {
        let c = db();
        add_user(&c, "ada", "ada@example.org", "Ada", "a long password", false).unwrap();
        let name = |e: &str| directory_user(&c, e, "X", None).unwrap().unwrap().username;
        assert_eq!(name("ada@other.org"), "ada-2");
        assert_eq!(name("ada@third.org"), "ada-3");
        assert_eq!(name("1 B\u{e9}a+x@example.org"), "u1bax");
    }

    #[test]
    fn usernames_are_normalized_and_checked() {
        assert_eq!(valid_username(" Ada.L ").unwrap(), "ada.l");
        for bad in ["", "1ada", "ada lovelace", "ada@example.org", &"a".repeat(33)] {
            assert!(valid_username(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn login_ignores_case_and_spaces() {
        let c = db();
        add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
        assert!(matches!(
            login(&c, " ADA ", "correct horse battery").unwrap(),
            Login::Ok { .. }
        ));
        for _ in 0..5 {
            login(&c, "ada", "wrong").unwrap();
        }
        assert!(matches!(
            login(&c, "Ada", "correct horse battery").unwrap(),
            Login::Throttled
        ));
    }

    #[test]
    fn e_mail_is_no_login_and_may_repeat() {
        let c = db();
        add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
        add_user(&c, "admin", "ada@example.org", "Admin", "another long password", true).unwrap();
        assert!(matches!(
            login(&c, "ada@example.org", "correct horse battery").unwrap(),
            Login::Invalid
        ));
        assert!(
            add_user(&c, "ADA", "x@example.org", "Other", "correct horse battery", false).is_err(),
            "taken"
        );
    }

    #[test]
    fn directory_accounts_never_use_a_local_password() {
        let c = db();
        add_user(&c, "ada", "ada@example.org", "Ada", "correct horse battery", false).unwrap();
        c.execute("UPDATE users SET directory=1", []).unwrap();
        assert!(matches!(
            login(&c, "ada", "correct horse battery").unwrap(),
            Login::Invalid
        ));
    }
}
