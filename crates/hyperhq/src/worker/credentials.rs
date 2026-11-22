//! Which Claude credential a run uses (spec 2026-11-12): the run's department's list top to bottom,
//! then the company's list. Exactly one goes into a run's environment: in `-p` mode a set
//! `ANTHROPIC_API_KEY` always wins in the CLI, which has no fallback of its own.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::audit::{self, Who};
use super::secrets::Vault;
use crate::db::{new_id, now_ms};

pub const API_KEY: &str = "api_key";
pub const SUBSCRIPTION: &str = "subscription";
/// No credential stored: the CLI uses its own login, which counts as a subscription.
pub const LOGIN: &str = "login";
/// The fixed secret names of older installs, moved into the lists at start (`migrate_legacy`).
pub const LEGACY_API_KEY: &str = "ANTHROPIC_API_KEY";
pub const LEGACY_SUBSCRIPTION: &str = "CLAUDE_CODE_OAUTH_TOKEN";
pub const LEGACY_FALLBACK: &str = "ANTHROPIC_API_KEY_FALLBACK";

pub const EXHAUSTED: &str = "exhausted";
pub const RATE_LIMITED: &str = "rate_limited";
/// It failed authentication (a broken or revoked value, or a passing error): skipped for
/// `REFUSED_RETRY_MS`, then tried again; replacing or resetting it ends that at once.
pub const REFUSED: &str = "refused";
pub const REFUSED_RETRY_MS: i64 = 30 * 60_000;

/// The vault secret holding a credential's value.
pub fn secret_name(id: &str) -> String {
    format!("claude:{id}")
}

/// Secrets only the worker hands out, and only as the run's chosen credential.
pub fn is_credential(name: &str) -> bool {
    name.starts_with("claude:")
        || name == LEGACY_API_KEY
        || name == LEGACY_SUBSCRIPTION
        || name == LEGACY_FALLBACK
        || name.starts_with("ANTHROPIC_API_KEY:")
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Credential {
    pub id: String,
    pub department_id: Option<String>,
    pub kind: String,
    pub label: String,
    pub position: i64,
}

impl Credential {
    pub fn is_subscription(&self) -> bool {
        self.kind == SUBSCRIPTION
    }

    /// The variable the CLI reads it from; none for its own login.
    pub fn env_var(&self) -> Option<&'static str> {
        match (self.id.as_str(), self.kind.as_str()) {
            (LOGIN, _) => None,
            (_, API_KEY) => Some("ANTHROPIC_API_KEY"),
            _ => Some("CLAUDE_CODE_OAUTH_TOKEN"),
        }
    }
}

fn login() -> Credential {
    Credential {
        id: LOGIN.into(),
        department_id: None,
        kind: SUBSCRIPTION.into(),
        label: "the CLI's own login".into(),
        position: 0,
    }
}

fn from_row(r: &rusqlite::Row) -> rusqlite::Result<Credential> {
    Ok(Credential {
        id: r.get(0)?,
        department_id: r.get(1)?,
        kind: r.get(2)?,
        label: r.get(3)?,
        position: r.get(4)?,
    })
}

const COLS: &str = "id, department_id, kind, label, position";

/// One level's list in its order: the company's (`None`) or a department's.
pub fn list(c: &Connection, dept: Option<&str>) -> anyhow::Result<Vec<Credential>> {
    let mut st = c.prepare(&format!(
        "SELECT {COLS} FROM credentials WHERE department_id IS ?1 ORDER BY position, created_ms"
    ))?;
    Ok(st.query_map([dept], from_row)?.collect::<Result<_, _>>()?)
}

pub fn get(c: &Connection, id: &str) -> anyhow::Result<Option<Credential>> {
    if id == LOGIN {
        return Ok(Some(login()));
    }
    Ok(
        c.query_row(&format!("SELECT {COLS} FROM credentials WHERE id=?1"), [id], from_row)
            .optional()?,
    )
}

/// What a run of `dept` may use, in order: its department's list, then the company's; the CLI's
/// login when nothing is stored.
pub fn candidates(c: &Connection, dept: Option<&str>) -> anyhow::Result<Vec<Credential>> {
    let mut out = match dept {
        Some(d) => list(c, Some(d))?,
        None => Vec::new(),
    };
    out.extend(list(c, None)?);
    if out.is_empty() {
        out.push(login());
    }
    Ok(out)
}

/// Why a credential is skipped right now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Block {
    pub state: String,
    pub since_ms: i64,
    pub until_ms: Option<i64>,
}

fn row(c: &Connection, id: &str) -> anyhow::Result<Option<Block>> {
    Ok(c.query_row(
        "SELECT state, since_ms, until_ms FROM credential_state WHERE name=?1",
        [id],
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

/// Why `cred` cannot be used now, if it cannot: its credit is used up, or it was refused or is
/// rate-limited until a time still ahead.
pub fn blocked(c: &Connection, cred: &Credential, now: i64) -> anyhow::Result<Option<Block>> {
    Ok(row(c, &cred.id)?.filter(|b| {
        b.state == EXHAUSTED
            // Refusals from before the retry have no end stored: they count from `since_ms`.
            || (b.state == REFUSED && b.until_ms.is_none() && b.since_ms + REFUSED_RETRY_MS > now)
            || b.until_ms.is_some_and(|u| u > now)
    }))
}

/// The credential a run of `dept` uses now, if any is free.
pub fn choose(c: &Connection, dept: Option<&str>, now: i64) -> anyhow::Result<Option<Credential>> {
    for cred in candidates(c, dept)? {
        if blocked(c, &cred, now)?.is_none() {
            return Ok(Some(cred));
        }
    }
    Ok(None)
}

/// When the first rate-limited or refused candidate frees up; `None` when only used-up credit blocks.
pub fn next_free_ms(c: &Connection, dept: Option<&str>, now: i64) -> anyhow::Result<Option<i64>> {
    let mut first: Option<i64> = None;
    for cred in candidates(c, dept)? {
        if let Some(u) = blocked(c, &cred, now)?.and_then(|b| b.until_ms) {
            first = Some(first.map_or(u, |f| f.min(u)));
        }
    }
    Ok(first)
}

/// Marks the credential's credit as used up. True when it was not marked yet (the first run to
/// notice files the inbox notice).
pub fn mark_exhausted(c: &Connection, id: &str, now: i64) -> anyhow::Result<bool> {
    mark(c, id, EXHAUSTED, now)
}

/// Marks the credential as refused (auth failure) for `REFUSED_RETRY_MS`; a retry that is refused
/// again starts the wait anew. True when it was not refused yet (only the first notices, so a dead
/// value does not file a notice per retry).
pub fn mark_refused(c: &Connection, id: &str, now: i64) -> anyhow::Result<bool> {
    let fresh = !row(c, id)?.is_some_and(|b| b.state == REFUSED);
    c.execute(
        "INSERT INTO credential_state(name, state, since_ms, until_ms) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(name) DO UPDATE SET
           since_ms = CASE WHEN state=?2 THEN since_ms ELSE ?3 END, state=?2, until_ms=?4",
        params![id, REFUSED, now, now + REFUSED_RETRY_MS],
    )?;
    Ok(fresh)
}

/// A chat was refused on it: a refusal whose wait is over waits anew. A chat never refuses a
/// credential the first time; task runs do that, with the notice.
pub fn refused_again(c: &Connection, id: &str, now: i64) -> anyhow::Result<()> {
    c.execute(
        "UPDATE credential_state SET until_ms=?3 WHERE name=?1 AND state=?2",
        params![id, REFUSED, now + REFUSED_RETRY_MS],
    )?;
    Ok(())
}

/// A run got past authentication with it: an earlier refusal is forgotten, so a later one files
/// a notice again.
pub fn passed(c: &Connection, id: &str) -> anyhow::Result<()> {
    c.execute("DELETE FROM credential_state WHERE name=?1 AND state=?2", [id, REFUSED])?;
    Ok(())
}

/// A state without end, until someone clears it.
fn mark(c: &Connection, id: &str, state: &str, now: i64) -> anyhow::Result<bool> {
    if row(c, id)?.is_some_and(|b| b.state == state) {
        return Ok(false);
    }
    c.execute(
        "INSERT INTO credential_state(name, state, since_ms, until_ms) VALUES(?1, ?2, ?3, NULL)
         ON CONFLICT(name) DO UPDATE SET state=?2, since_ms=?3, until_ms=NULL",
        params![id, state, now],
    )?;
    Ok(true)
}

/// Marks the credential rate-limited until `until`; never shortens, never overrides exhaustion or
/// a refusal still waiting for its retry.
pub fn mark_limited(c: &Connection, id: &str, until: i64, now: i64) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO credential_state(name, state, since_ms, until_ms) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(name) DO UPDATE SET
           since_ms = CASE WHEN state=?2 AND until_ms IS NOT NULL AND until_ms > ?3 THEN since_ms ELSE ?3 END,
           until_ms = CASE WHEN state=?2 THEN MAX(COALESCE(until_ms, 0), ?4) ELSE ?4 END,
           state = ?2
         WHERE state=?2 OR (state=?5 AND COALESCE(until_ms, since_ms + ?6) <= ?3)",
        params![id, RATE_LIMITED, now, until, REFUSED, REFUSED_RETRY_MS],
    )?;
    Ok(())
}

/// "Use again", or a new value: the credential starts fresh.
pub fn clear(c: &Connection, id: &str) -> anyhow::Result<bool> {
    Ok(c.execute("DELETE FROM credential_state WHERE name=?1", [id])? > 0)
}

fn default_label(c: &Connection, dept: Option<&str>, kind: &str) -> anyhow::Result<String> {
    let n: i64 = c.query_row(
        "SELECT COUNT(*) FROM credentials WHERE department_id IS ?1 AND kind=?2",
        params![dept, kind],
        |r| r.get(0),
    )?;
    let base = if kind == API_KEY { "API key" } else { "Subscription" };
    Ok(if kind == API_KEY || n > 0 {
        format!("{base} {}", n + 1)
    } else {
        base.to_owned()
    })
}

/// Appends a credential to the end of its level's list.
pub fn add(
    vault: &Vault,
    c: &Connection,
    dept: Option<&str>,
    kind: &str,
    label: Option<&str>,
    value: &str,
    who: Who,
) -> anyhow::Result<Credential> {
    anyhow::ensure!(
        kind == API_KEY || kind == SUBSCRIPTION,
        "kind is api_key or subscription"
    );
    anyhow::ensure!(!value.trim().is_empty(), "the value is empty");
    let label = match label.map(str::trim).filter(|l| !l.is_empty()) {
        Some(l) => l.to_owned(),
        None => default_label(c, dept, kind)?,
    };
    anyhow::ensure!(label.chars().count() <= 60, "the label is longer than 60 characters");
    let id = new_id();
    c.execute(
        "INSERT INTO credentials(id, department_id, kind, label, position, created_ms)
         VALUES(?1, ?2, ?3, ?4, (SELECT COALESCE(MAX(position), -1) + 1 FROM credentials WHERE department_id IS ?2), ?5)",
        params![id, dept, kind, label, now_ms()],
    )?;
    vault.put(c, &secret_name(&id), value.trim(), who)?;
    audit::record(
        c,
        who,
        "credential.add",
        &id,
        &serde_json::json!({"kind": kind, "label": label, "department": dept}),
    )?;
    Ok(get(c, &id)?.expect("inserted"))
}

/// A new value (topped-up or another key) starts without the old one's state.
pub fn set_value(vault: &Vault, c: &Connection, id: &str, value: &str, who: Who) -> anyhow::Result<()> {
    anyhow::ensure!(!value.trim().is_empty(), "the value is empty");
    vault.put(c, &secret_name(id), value.trim(), who)?;
    clear(c, id)?;
    Ok(())
}

pub fn rename(c: &Connection, id: &str, label: &str, who: Who) -> anyhow::Result<()> {
    let label = label.trim();
    anyhow::ensure!(
        !label.is_empty() && label.chars().count() <= 60,
        "a label has 1 to 60 characters"
    );
    c.execute("UPDATE credentials SET label=?2 WHERE id=?1", params![id, label])?;
    audit::record(c, who, "credential.rename", id, &serde_json::json!({"label": label}))?;
    Ok(())
}

pub fn remove(c: &Connection, id: &str, who: Who) -> anyhow::Result<bool> {
    if c.execute("DELETE FROM credentials WHERE id=?1", [id])? == 0 {
        return Ok(false);
    }
    super::secrets::delete(c, &secret_name(id), who)?;
    clear(c, id)?;
    audit::record(c, who, "credential.remove", id, &serde_json::json!({}))?;
    Ok(true)
}

/// Sets a level's order. `ids` must be exactly that level's credentials.
pub fn reorder(c: &Connection, dept: Option<&str>, ids: &[String], who: Who) -> anyhow::Result<()> {
    let mut have: Vec<String> = list(c, dept)?.into_iter().map(|x| x.id).collect();
    let mut want = ids.to_vec();
    have.sort();
    want.sort();
    anyhow::ensure!(
        have == want,
        "the order must name every credential of the list exactly once"
    );
    for (i, id) in ids.iter().enumerate() {
        c.execute("UPDATE credentials SET position=?2 WHERE id=?1", params![id, i as i64])?;
    }
    audit::record(
        c,
        who,
        "credential.order",
        dept.unwrap_or("company"),
        &serde_json::json!({"ids": ids}),
    )?;
    Ok(())
}

/// A department leaves: its list goes with it (also when merged, like its budget).
pub fn drop_department(c: &Connection, dept: &str) -> anyhow::Result<()> {
    for cred in list(c, Some(dept))? {
        remove(c, &cred.id, Who::SYSTEM)?;
    }
    Ok(())
}

/// Moves the fixed secrets of older installs into the lists (re-encrypted: the vault binds the
/// name) and deletes them. API key first; subscription first when the old fallback key existed,
/// which then follows it as an API key.
pub fn migrate_legacy(vault: &Vault, c: &mut Connection) -> anyhow::Result<()> {
    let fallback = vault.read(c, LEGACY_FALLBACK, Who::SYSTEM)?.is_some();
    let company = if fallback {
        [
            (LEGACY_SUBSCRIPTION, SUBSCRIPTION),
            (LEGACY_API_KEY, API_KEY),
            (LEGACY_FALLBACK, API_KEY),
        ]
    } else {
        [
            (LEGACY_API_KEY, API_KEY),
            (LEGACY_SUBSCRIPTION, SUBSCRIPTION),
            (LEGACY_FALLBACK, API_KEY),
        ]
    };
    let mut moves: Vec<(String, Option<String>, &str)> =
        company.iter().map(|(n, k)| ((*n).to_owned(), None, *k)).collect();
    let depts: Vec<String> = c
        .prepare("SELECT name FROM secrets WHERE name LIKE 'ANTHROPIC_API_KEY:%'")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for n in depts {
        let d = n["ANTHROPIC_API_KEY:".len()..].to_owned();
        let known: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM departments WHERE id=?1)", [&d], |r| {
            r.get(0)
        })?;
        if known {
            moves.push((n, Some(d), API_KEY));
        }
    }
    let tx = c.transaction()?;
    for (name, dept, kind) in moves {
        let Some(v) = vault.read(&tx, &name, Who::SYSTEM)? else {
            continue;
        };
        add(vault, &tx, dept.as_deref(), kind, None, &v, Who::SYSTEM)?;
        super::secrets::delete(&tx, &name, Who::SYSTEM)?;
        tracing::info!("moved the secret {name} into the Claude credentials");
    }
    tx.commit()?;
    Ok(())
}

/// One credential as the settings page shows it.
#[derive(Debug, Serialize)]
pub struct Status {
    #[serde(flatten)]
    pub credential: Credential,
    pub updated_ms: Option<i64>,
    pub block: Option<Block>,
}

pub fn status(c: &Connection, cred: &Credential, now: i64) -> anyhow::Result<Status> {
    let updated_ms: Option<i64> = c
        .query_row(
            "SELECT updated_ms FROM secrets WHERE name=?1",
            [secret_name(&cred.id)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(Status {
        credential: cred.clone(),
        updated_ms,
        block: blocked(c, cred, now)?,
    })
}

/// Which credential runs of `dept` use now, and why the ones before it are skipped.
#[derive(Debug, Serialize)]
pub struct Active {
    /// `None`: none is free, runs wait.
    pub credential: Option<Credential>,
    pub skipped: Vec<Status>,
}

pub fn active(c: &Connection, dept: Option<&str>, now: i64) -> anyhow::Result<Active> {
    let mut skipped = Vec::new();
    for cred in candidates(c, dept)? {
        let s = status(c, &cred, now)?;
        if s.block.is_none() {
            return Ok(Active {
                credential: Some(cred),
                skipped,
            });
        }
        skipped.push(s);
    }
    Ok(Active {
        credential: None,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    fn setup() -> (Connection, tempfile::TempDir, Vault) {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        c.execute(
            "INSERT INTO departments(id, name, created_ms) VALUES('ops', 'Ops', 0)",
            [],
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(&dir.path().join("k")).unwrap();
        (c, dir, vault)
    }

    fn ids(v: &[Credential]) -> Vec<&str> {
        v.iter().map(|x| x.label.as_str()).collect()
    }

    fn chosen(c: &Connection, dept: Option<&str>, now: i64) -> Option<String> {
        choose(c, dept, now).unwrap().map(|x| x.label)
    }

    #[test]
    fn lists_in_order_department_first() {
        let (c, _d, v) = setup();
        assert_eq!(chosen(&c, Some("ops"), 0).as_deref(), Some("the CLI's own login"));
        let k1 = add(&v, &c, None, API_KEY, None, "k1", Who::SYSTEM).unwrap();
        let sub = add(&v, &c, None, SUBSCRIPTION, None, "tok", Who::SYSTEM).unwrap();
        let k2 = add(&v, &c, None, API_KEY, None, "k2", Who::SYSTEM).unwrap();
        assert_eq!(
            ids(&list(&c, None).unwrap()),
            ["API key 1", "Subscription", "API key 2"]
        );
        assert_eq!(chosen(&c, None, 0).as_deref(), Some("API key 1"));
        // "API key 2 first, then the subscription, then API key 1".
        reorder(&c, None, &[k2.id.clone(), sub.id.clone(), k1.id.clone()], Who::SYSTEM).unwrap();
        assert_eq!(chosen(&c, Some("ops"), 0).as_deref(), Some("API key 2"));
        assert!(
            reorder(&c, None, std::slice::from_ref(&k2.id), Who::SYSTEM).is_err(),
            "every credential, once"
        );
        add(&v, &c, Some("ops"), API_KEY, Some("Ops key"), "dk", Who::SYSTEM).unwrap();
        assert_eq!(
            ids(&candidates(&c, Some("ops")).unwrap()),
            ["Ops key", "API key 2", "Subscription", "API key 1"]
        );
        assert_eq!(
            chosen(&c, None, 0).as_deref(),
            Some("API key 2"),
            "other departments: the company's"
        );
        assert_eq!(k1.env_var(), Some("ANTHROPIC_API_KEY"));
        assert_eq!(sub.env_var(), Some("CLAUDE_CODE_OAUTH_TOKEN"));
    }

    #[test]
    fn exhausted_and_limited_credentials_are_skipped() {
        let (c, _d, v) = setup();
        let ops = add(&v, &c, Some("ops"), API_KEY, None, "dk", Who::SYSTEM).unwrap();
        let k = add(&v, &c, None, API_KEY, None, "key", Who::SYSTEM).unwrap();
        add(&v, &c, None, SUBSCRIPTION, None, "tok", Who::SYSTEM).unwrap();
        // The department's key is used up: its runs fall through to the company list.
        assert!(mark_exhausted(&c, &ops.id, 5).unwrap());
        assert!(!mark_exhausted(&c, &ops.id, 6).unwrap(), "only the first notices");
        assert_eq!(chosen(&c, Some("ops"), 10).as_deref(), Some("API key 1"));
        mark_limited(&c, &k.id, 100, 10).unwrap();
        assert_eq!(chosen(&c, Some("ops"), 10).as_deref(), Some("Subscription"));
        assert_eq!(next_free_ms(&c, Some("ops"), 10).unwrap(), Some(100));
        assert_eq!(
            chosen(&c, Some("ops"), 100).as_deref(),
            Some("API key 1"),
            "the key's limit ended"
        );
        // Exhaustion has no end until someone clears it; a rate limit never overrides it.
        mark_exhausted(&c, &k.id, 200).unwrap();
        mark_limited(&c, &k.id, 900, 200).unwrap();
        let b = blocked(&c, &k, 10_000).unwrap().unwrap();
        assert_eq!((b.state.as_str(), b.since_ms, b.until_ms), (EXHAUSTED, 200, None));
        let a = active(&c, Some("ops"), 10_000).unwrap();
        assert_eq!(a.credential.map(|x| x.label).as_deref(), Some("Subscription"));
        let why: Vec<&str> = a.skipped.iter().map(|s| s.credential.id.as_str()).collect();
        assert_eq!(why, [ops.id.as_str(), k.id.as_str()]);
        // A new value starts fresh.
        set_value(&v, &c, &k.id, "topped-up", Who::SYSTEM).unwrap();
        assert_eq!(chosen(&c, None, 10_000).as_deref(), Some("API key 1"));
    }

    #[test]
    fn a_refused_credential_is_skipped_until_replaced() {
        let (c, _d, v) = setup();
        let k = add(&v, &c, None, API_KEY, None, "broken", Who::SYSTEM).unwrap();
        add(&v, &c, None, SUBSCRIPTION, None, "tok", Who::SYSTEM).unwrap();
        assert!(mark_refused(&c, &k.id, 5).unwrap());
        assert!(!mark_refused(&c, &k.id, 6).unwrap(), "only the first notices");
        mark_limited(&c, &k.id, 900, 7).unwrap();
        let b = blocked(&c, &k, 10_000).unwrap().unwrap();
        assert_eq!(
            (b.state.as_str(), b.since_ms, b.until_ms),
            (REFUSED, 5, Some(6 + REFUSED_RETRY_MS))
        );
        let a = active(&c, None, 10_000).unwrap();
        assert_eq!(a.credential.map(|x| x.label).as_deref(), Some("Subscription"));
        assert_eq!(a.skipped[0].credential.id, k.id);
        set_value(&v, &c, &k.id, "fixed", Who::SYSTEM).unwrap();
        assert_eq!(chosen(&c, None, 10_000).as_deref(), Some("API key 1"));
        // "Use again" ends the wait just as well.
        mark_refused(&c, &k.id, 20_000).unwrap();
        assert!(clear(&c, &k.id).unwrap());
        assert_eq!(chosen(&c, None, 20_000).as_deref(), Some("API key 1"));
    }

    /// An auth error can pass: a refused credential is tried again after the wait, and one that is
    /// refused again waits anew without a second notice.
    #[test]
    fn a_refused_credential_is_tried_again_after_a_while() {
        let (c, _d, v) = setup();
        let k = add(&v, &c, None, API_KEY, None, "flaky", Who::SYSTEM).unwrap();
        add(&v, &c, None, SUBSCRIPTION, None, "tok", Who::SYSTEM).unwrap();
        let back = 5 + REFUSED_RETRY_MS;
        assert!(mark_refused(&c, &k.id, 5).unwrap());
        assert_eq!(chosen(&c, None, back - 1).as_deref(), Some("Subscription"));
        assert_eq!(
            next_free_ms(&c, None, back - 1).unwrap(),
            Some(back),
            "runs waiting for it wake then"
        );
        assert_eq!(chosen(&c, None, back).as_deref(), Some("API key 1"), "back in rotation");
        // The retry is refused too: no new notice, the wait starts again, the first time stays.
        assert!(!mark_refused(&c, &k.id, back).unwrap());
        let b = blocked(&c, &k, back).unwrap().unwrap();
        assert_eq!((b.since_ms, b.until_ms), (5, Some(back + REFUSED_RETRY_MS)));
        // A run gets past the login: the refusal is forgotten and a later one notices again.
        passed(&c, &k.id).unwrap();
        assert!(blocked(&c, &k, back).unwrap().is_none());
        assert!(mark_refused(&c, &k.id, back + 1).unwrap());
        // A rate limit takes over a refusal whose wait is over, but not one still waiting.
        let later = back + 1 + REFUSED_RETRY_MS;
        mark_limited(&c, &k.id, later + 500, later - 1).unwrap();
        assert_eq!(blocked(&c, &k, later - 1).unwrap().unwrap().state, REFUSED);
        mark_limited(&c, &k.id, later + 500, later).unwrap();
        let b = blocked(&c, &k, later).unwrap().unwrap();
        assert_eq!(
            (b.state.as_str(), b.since_ms, b.until_ms),
            (RATE_LIMITED, later, Some(later + 500))
        );
        // Passing never clears another state.
        passed(&c, &k.id).unwrap();
        assert!(blocked(&c, &k, later).unwrap().is_some());
        // A chat refused on a credential whose wait is over re-arms it, but never refuses a new one.
        let other = add(&v, &c, None, API_KEY, None, "other", Who::SYSTEM).unwrap();
        refused_again(&c, &other.id, later).unwrap();
        assert!(blocked(&c, &other, later).unwrap().is_none());
        mark_refused(&c, &other.id, 0).unwrap();
        assert!(blocked(&c, &other, later).unwrap().is_none(), "its wait is over");
        refused_again(&c, &other.id, later).unwrap();
        assert_eq!(
            blocked(&c, &other, later).unwrap().and_then(|b| b.until_ms),
            Some(later + REFUSED_RETRY_MS)
        );
    }

    /// Refusals stored before the retry existed have no end: they count from when they happened.
    #[test]
    fn an_old_refusal_without_an_end_is_tried_again_too() {
        let (c, _d, v) = setup();
        let k = add(&v, &c, None, API_KEY, None, "old", Who::SYSTEM).unwrap();
        c.execute(
            "INSERT INTO credential_state(name, state, since_ms, until_ms) VALUES(?1, ?2, 5, NULL)",
            [&k.id, REFUSED],
        )
        .unwrap();
        assert!(blocked(&c, &k, 4 + REFUSED_RETRY_MS).unwrap().is_some());
        assert!(blocked(&c, &k, 5 + REFUSED_RETRY_MS).unwrap().is_none());
        assert!(
            !mark_refused(&c, &k.id, 10 + REFUSED_RETRY_MS).unwrap(),
            "it noticed before"
        );
    }

    /// Tokens of different Claude accounts have their own limits: one limited token does not
    /// hold back the next.
    #[test]
    fn a_limited_subscription_does_not_block_another() {
        let (c, _d, v) = setup();
        let a = add(&v, &c, None, SUBSCRIPTION, Some("Ada's"), "tok-a", Who::SYSTEM).unwrap();
        add(&v, &c, None, SUBSCRIPTION, Some("Bob's"), "tok-b", Who::SYSTEM).unwrap();
        mark_limited(&c, &a.id, 100, 10).unwrap();
        assert_eq!(chosen(&c, None, 10).as_deref(), Some("Bob's"));
        // A later limit without a reset time never shortens the first.
        mark_limited(&c, &a.id, 50, 20).unwrap();
        assert_eq!(blocked(&c, &a, 60).unwrap().and_then(|b| b.until_ms), Some(100));
    }

    #[test]
    fn removing_and_dropping_a_department_take_the_value_along() {
        let (c, _d, v) = setup();
        let k = add(&v, &c, Some("ops"), API_KEY, None, "dk", Who::SYSTEM).unwrap();
        mark_exhausted(&c, &k.id, 1).unwrap();
        drop_department(&c, "ops").unwrap();
        assert!(list(&c, Some("ops")).unwrap().is_empty());
        assert_eq!(v.read(&c, &secret_name(&k.id), Who::SYSTEM).unwrap(), None);
        assert!(row(&c, &k.id).unwrap().is_none());
    }

    #[test]
    fn old_fixed_secrets_become_list_rows() {
        let (mut c, _d, v) = setup();
        v.put(&c, LEGACY_SUBSCRIPTION, "tok", Who::SYSTEM).unwrap();
        v.put(&c, LEGACY_FALLBACK, "sk-fb", Who::SYSTEM).unwrap();
        v.put(&c, "ANTHROPIC_API_KEY:ops", "sk-ops", Who::SYSTEM).unwrap();
        migrate_legacy(&v, &mut c).unwrap();
        let company = list(&c, None).unwrap();
        assert_eq!(
            ids(&company),
            ["Subscription", "API key 1"],
            "the subscription stays first"
        );
        assert_eq!(
            v.read(&c, &secret_name(&company[1].id), Who::SYSTEM)
                .unwrap()
                .as_deref(),
            Some("sk-fb")
        );
        assert_eq!(ids(&list(&c, Some("ops")).unwrap()), ["API key 1"]);
        for n in [LEGACY_SUBSCRIPTION, LEGACY_FALLBACK, "ANTHROPIC_API_KEY:ops"] {
            assert_eq!(v.read(&c, n, Who::SYSTEM).unwrap(), None, "{n} is gone");
        }
        // Nothing left to move: a second start changes nothing.
        migrate_legacy(&v, &mut c).unwrap();
        assert_eq!(list(&c, None).unwrap().len(), 2);
        // A fresh install: the wizard's one secret becomes the first row.
        let (mut c, _d, v) = setup();
        v.put(&c, LEGACY_API_KEY, "sk", Who::SYSTEM).unwrap();
        migrate_legacy(&v, &mut c).unwrap();
        assert_eq!(ids(&list(&c, None).unwrap()), ["API key 1"]);
    }
}
