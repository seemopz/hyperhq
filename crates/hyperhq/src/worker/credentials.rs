//! Which Claude credential a run uses (spec 2026-11-12): a department's own API key first, then
//! the company's API key and subscription token in the company's order. Exactly one goes into a
//! run's environment: in `-p` mode a set `ANTHROPIC_API_KEY` always wins in the CLI, which has no
//! fallback of its own.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::audit::Who;
use super::secrets::Vault;

pub const API_KEY: &str = "ANTHROPIC_API_KEY";
pub const SUBSCRIPTION: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// No credential stored: the CLI uses its own login, which counts as the subscription.
pub const LOGIN: &str = "login";
pub const ORDER_SETTING: &str = "credential_order";
/// The key the subscription used to switch to while rate-limited; moved to `API_KEY` at start.
pub const LEGACY_FALLBACK: &str = "ANTHROPIC_API_KEY_FALLBACK";

pub const EXHAUSTED: &str = "exhausted";
pub const RATE_LIMITED: &str = "rate_limited";

pub fn department_key(dept: &str) -> String {
    format!("{API_KEY}:{dept}")
}

/// Secrets only the worker hands out, and only as the run's chosen credential.
pub fn is_credential(name: &str) -> bool {
    name == API_KEY || name == SUBSCRIPTION || name.starts_with("ANTHROPIC_API_KEY:")
}

pub fn is_subscription(name: &str) -> bool {
    name == SUBSCRIPTION || name == LOGIN
}

/// The variable the CLI reads the credential from; none for its own login.
pub fn env_var(name: &str) -> Option<&'static str> {
    match name {
        LOGIN => None,
        SUBSCRIPTION => Some(SUBSCRIPTION),
        _ => Some(API_KEY),
    }
}

/// How people read the credential's name.
pub fn label(name: &str) -> &'static str {
    match name {
        API_KEY => "the company API key",
        SUBSCRIPTION => "the subscription",
        LOGIN => "the CLI's own login",
        _ => "the department's API key",
    }
}

/// Why a credential is skipped right now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Block {
    pub state: String,
    pub since_ms: i64,
    pub until_ms: Option<i64>,
}

fn row(c: &Connection, name: &str) -> anyhow::Result<Option<Block>> {
    Ok(c.query_row(
        "SELECT state, since_ms, until_ms FROM credential_state WHERE name=?1",
        [name],
        |r| {
            Ok(Block {
                state: r.get(0)?,
                since_ms: r.get(1)?,
                until_ms: r.get(2)?,
            })
        },
    )
    .optional()?)
}

fn stored(c: &Connection, name: &str) -> anyhow::Result<bool> {
    Ok(
        c.query_row("SELECT EXISTS(SELECT 1 FROM secrets WHERE name=?1)", [name], |r| {
            r.get(0)
        })?,
    )
}

/// The company's two credentials in its order (`credential_order`).
pub fn company_order(c: &Connection) -> anyhow::Result<[&'static str; 2]> {
    Ok(match super::domain::setting(c, ORDER_SETTING, None)?.as_str() {
        "subscription,api_key" => [SUBSCRIPTION, API_KEY],
        _ => [API_KEY, SUBSCRIPTION],
    })
}

/// The stored credentials a run of `dept` may use, in order; the CLI's login when none is stored.
pub fn candidates(c: &Connection, dept: Option<&str>) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    if let Some(d) = dept {
        let k = department_key(d);
        if stored(c, &k)? {
            out.push(k);
        }
    }
    for n in company_order(c)? {
        if stored(c, n)? {
            out.push(n.to_owned());
        }
    }
    if out.is_empty() {
        out.push(LOGIN.to_owned());
    }
    Ok(out)
}

/// Why `name` cannot be used now, if it cannot. The subscription's rate limit is the account
/// pause (shared through the front); its row only remembers since when, for people.
pub fn blocked(c: &Connection, name: &str, account_paused_until: i64, now: i64) -> anyhow::Result<Option<Block>> {
    let r = row(c, name)?;
    if let Some(b) = &r
        && b.state == EXHAUSTED
    {
        return Ok(r);
    }
    if is_subscription(name) {
        if account_paused_until <= now {
            return Ok(None);
        }
        let since_ms = r.filter(|b| b.state == RATE_LIMITED).map_or(now, |b| b.since_ms);
        return Ok(Some(Block {
            state: RATE_LIMITED.into(),
            since_ms,
            until_ms: Some(account_paused_until),
        }));
    }
    Ok(r.filter(|b| b.until_ms.is_some_and(|u| u > now)))
}

/// The credential a run of `dept` uses now, if any is available.
pub fn choose(
    c: &Connection,
    dept: Option<&str>,
    account_paused_until: i64,
    now: i64,
) -> anyhow::Result<Option<String>> {
    for n in candidates(c, dept)? {
        if blocked(c, &n, account_paused_until, now)?.is_none() {
            return Ok(Some(n));
        }
    }
    Ok(None)
}

/// When the first rate-limited candidate frees up; `None` when only used-up credit blocks.
pub fn next_free_ms(
    c: &Connection,
    dept: Option<&str>,
    account_paused_until: i64,
    now: i64,
) -> anyhow::Result<Option<i64>> {
    let mut first: Option<i64> = None;
    for n in candidates(c, dept)? {
        if let Some(u) = blocked(c, &n, account_paused_until, now)?.and_then(|b| b.until_ms) {
            first = Some(first.map_or(u, |f| f.min(u)));
        }
    }
    Ok(first)
}

/// Marks the credential's credit as used up. True when it was not marked yet (the first run to
/// notice files the inbox notice).
pub fn mark_exhausted(c: &Connection, name: &str, now: i64) -> anyhow::Result<bool> {
    if row(c, name)?.is_some_and(|b| b.state == EXHAUSTED) {
        return Ok(false);
    }
    c.execute(
        "INSERT INTO credential_state(name, state, since_ms, until_ms) VALUES(?1, ?2, ?3, NULL)
         ON CONFLICT(name) DO UPDATE SET state=?2, since_ms=?3, until_ms=NULL",
        params![name, EXHAUSTED, now],
    )?;
    Ok(true)
}

/// Marks the credential rate-limited until `until`; never shortens, never overrides exhaustion.
pub fn mark_limited(c: &Connection, name: &str, until: i64, now: i64) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO credential_state(name, state, since_ms, until_ms) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(name) DO UPDATE SET
           since_ms = CASE WHEN until_ms IS NOT NULL AND until_ms > ?3 THEN since_ms ELSE ?3 END,
           until_ms = MAX(COALESCE(until_ms, 0), ?4)
         WHERE state=?2",
        params![name, RATE_LIMITED, now, until],
    )?;
    Ok(())
}

/// "Use again", or a new value: the credential starts fresh.
pub fn clear(c: &Connection, name: &str) -> anyhow::Result<bool> {
    Ok(c.execute("DELETE FROM credential_state WHERE name=?1", [name])? > 0)
}

/// Moves the old fallback key to `ANTHROPIC_API_KEY` (re-encrypted: the vault binds the name)
/// and keeps such a company subscription-first, as it was.
pub fn migrate_fallback(vault: &Vault, c: &mut Connection) -> anyhow::Result<()> {
    let Some(v) = vault.read(c, LEGACY_FALLBACK, Who::SYSTEM)? else {
        return Ok(());
    };
    if stored(c, API_KEY)? {
        tracing::warn!("both {API_KEY} and {LEGACY_FALLBACK} are stored; runs use {API_KEY}, the other is unused");
        return Ok(());
    }
    let tx = c.transaction()?;
    vault.put(&tx, API_KEY, &v, Who::SYSTEM)?;
    super::secrets::delete(&tx, LEGACY_FALLBACK, Who::SYSTEM)?;
    tx.execute(
        "INSERT OR IGNORE INTO settings(key, project_id, value) VALUES(?1, '', 'subscription,api_key')",
        [ORDER_SETTING],
    )?;
    tx.commit()?;
    tracing::info!("moved {LEGACY_FALLBACK} to {API_KEY}; the subscription stays first");
    Ok(())
}

/// One credential as the settings page shows it.
#[derive(Debug, Serialize)]
pub struct Status {
    pub name: String,
    pub stored: bool,
    pub updated_ms: Option<i64>,
    pub block: Option<Block>,
}

pub fn status(c: &Connection, name: &str, account_paused_until: i64, now: i64) -> anyhow::Result<Status> {
    let updated_ms: Option<i64> = c
        .query_row("SELECT updated_ms FROM secrets WHERE name=?1", [name], |r| r.get(0))
        .optional()?;
    Ok(Status {
        name: name.to_owned(),
        stored: updated_ms.is_some(),
        updated_ms,
        block: blocked(c, name, account_paused_until, now)?,
    })
}

/// Which credential runs of `dept` use now, and why the ones before it are skipped.
#[derive(Debug, Serialize)]
pub struct Active {
    /// `None`: none is free, runs wait.
    pub name: Option<String>,
    pub skipped: Vec<Status>,
}

pub fn active(c: &Connection, dept: Option<&str>, account_paused_until: i64, now: i64) -> anyhow::Result<Active> {
    let mut skipped = Vec::new();
    for n in candidates(c, dept)? {
        let s = status(c, &n, account_paused_until, now)?;
        if s.block.is_none() {
            return Ok(Active {
                name: Some(n),
                skipped,
            });
        }
        skipped.push(s);
    }
    Ok(Active { name: None, skipped })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    fn setup() -> (Connection, tempfile::TempDir, Vault) {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        (c, dir, vault)
    }

    #[test]
    fn company_order_and_department_override() {
        let (c, _d, v) = setup();
        assert_eq!(choose(&c, Some("ops"), 0, 0).unwrap().as_deref(), Some(LOGIN));
        v.put(&c, SUBSCRIPTION, "tok", Who::SYSTEM).unwrap();
        assert_eq!(choose(&c, Some("ops"), 0, 0).unwrap().as_deref(), Some(SUBSCRIPTION));
        v.put(&c, API_KEY, "key", Who::SYSTEM).unwrap();
        assert_eq!(
            choose(&c, Some("ops"), 0, 0).unwrap().as_deref(),
            Some(API_KEY),
            "API key first by default"
        );
        c.execute(
            "INSERT INTO settings(key, project_id, value) VALUES(?1, '', 'subscription,api_key')",
            [ORDER_SETTING],
        )
        .unwrap();
        assert_eq!(choose(&c, None, 0, 0).unwrap().as_deref(), Some(SUBSCRIPTION));
        v.put(&c, &department_key("ops"), "dk", Who::SYSTEM).unwrap();
        assert_eq!(
            choose(&c, Some("ops"), 0, 0).unwrap().as_deref(),
            Some("ANTHROPIC_API_KEY:ops")
        );
        assert_eq!(choose(&c, Some("dev"), 0, 0).unwrap().as_deref(), Some(SUBSCRIPTION));
    }

    #[test]
    fn exhausted_and_limited_credentials_are_skipped() {
        let (c, _d, v) = setup();
        v.put(&c, API_KEY, "key", Who::SYSTEM).unwrap();
        v.put(&c, SUBSCRIPTION, "tok", Who::SYSTEM).unwrap();
        v.put(&c, &department_key("ops"), "dk", Who::SYSTEM).unwrap();
        // The department's key is used up: its runs fall through to the company chain.
        assert!(mark_exhausted(&c, "ANTHROPIC_API_KEY:ops", 5).unwrap());
        assert!(
            !mark_exhausted(&c, "ANTHROPIC_API_KEY:ops", 6).unwrap(),
            "only the first notices"
        );
        assert_eq!(choose(&c, Some("ops"), 0, 10).unwrap().as_deref(), Some(API_KEY));
        mark_limited(&c, API_KEY, 100, 10).unwrap();
        assert_eq!(choose(&c, Some("ops"), 0, 10).unwrap().as_deref(), Some(SUBSCRIPTION));
        // The subscription's rate limit is the account pause.
        assert_eq!(choose(&c, Some("ops"), 50, 10).unwrap(), None);
        assert_eq!(next_free_ms(&c, Some("ops"), 50, 10).unwrap(), Some(50));
        assert_eq!(choose(&c, Some("ops"), 50, 60).unwrap().as_deref(), Some(SUBSCRIPTION));
        assert_eq!(
            choose(&c, Some("ops"), 0, 100).unwrap().as_deref(),
            Some(API_KEY),
            "the key's limit ended"
        );
        // Exhaustion has no end until someone clears it; a rate limit never overrides it.
        mark_exhausted(&c, API_KEY, 200).unwrap();
        mark_limited(&c, API_KEY, 900, 200).unwrap();
        let b = blocked(&c, API_KEY, 0, 10_000).unwrap().unwrap();
        assert_eq!((b.state.as_str(), b.since_ms, b.until_ms), (EXHAUSTED, 200, None));
        let a = active(&c, Some("ops"), 0, 10_000).unwrap();
        assert_eq!(a.name.as_deref(), Some(SUBSCRIPTION));
        let why: Vec<&str> = a.skipped.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(why, ["ANTHROPIC_API_KEY:ops", API_KEY]);
        assert!(clear(&c, API_KEY).unwrap());
        assert_eq!(choose(&c, None, 0, 10_000).unwrap().as_deref(), Some(API_KEY));
    }

    #[test]
    fn a_new_value_clears_the_state() {
        let (c, _d, v) = setup();
        v.put(&c, API_KEY, "key", Who::SYSTEM).unwrap();
        mark_exhausted(&c, API_KEY, 1).unwrap();
        v.put(&c, API_KEY, "topped-up", Who::SYSTEM).unwrap();
        assert!(blocked(&c, API_KEY, 0, 2).unwrap().is_none());
    }

    #[test]
    fn the_old_fallback_key_becomes_the_api_key_after_the_subscription() {
        let (mut c, _d, v) = setup();
        v.put(&c, SUBSCRIPTION, "tok", Who::SYSTEM).unwrap();
        v.put(&c, LEGACY_FALLBACK, "sk-fb", Who::SYSTEM).unwrap();
        migrate_fallback(&v, &mut c).unwrap();
        assert_eq!(v.read(&c, API_KEY, Who::SYSTEM).unwrap().as_deref(), Some("sk-fb"));
        assert_eq!(v.read(&c, LEGACY_FALLBACK, Who::SYSTEM).unwrap(), None);
        assert_eq!(candidates(&c, None).unwrap(), [SUBSCRIPTION, API_KEY]);
        // Nothing left to move: a second start changes nothing.
        migrate_fallback(&v, &mut c).unwrap();
        assert_eq!(candidates(&c, None).unwrap(), [SUBSCRIPTION, API_KEY]);
    }
}
