//! The append-only audit log (spec §14). Written in the same transaction as the change it records.

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::db::now_ms;

/// Who made a change, as recorded in the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Who<'a> {
    pub kind: &'a str,
    pub id: &'a str,
}

impl Who<'static> {
    pub const SYSTEM: Who<'static> = Who {
        kind: "system",
        id: "scheduler",
    };
}

pub fn record(c: &Connection, who: Who, action: &str, target: &str, detail: &serde_json::Value) -> anyhow::Result<()> {
    c.execute(
        "INSERT INTO audit(ts_ms, actor_kind, actor_id, action, target, detail) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![now_ms(), who.kind, who.id, action, target, detail.to_string()],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub seq: i64,
    pub ts_ms: i64,
    pub actor_kind: String,
    pub actor_id: String,
    pub action: String,
    pub target: String,
    pub detail: serde_json::Value,
}

pub fn after(c: &Connection, seq: i64, limit: i64) -> anyhow::Result<Vec<Entry>> {
    entries(c, "WHERE seq > ?1 ORDER BY seq LIMIT ?2", seq, limit)
}

/// The newest entries before `seq`, newest first (for reading the log backwards).
pub fn before(c: &Connection, seq: i64, limit: i64) -> anyhow::Result<Vec<Entry>> {
    entries(c, "WHERE seq < ?1 ORDER BY seq DESC LIMIT ?2", seq, limit)
}

fn entries(c: &Connection, filter: &str, seq: i64, limit: i64) -> anyhow::Result<Vec<Entry>> {
    let mut st = c.prepare(&format!(
        "SELECT seq, ts_ms, actor_kind, actor_id, action, target, detail FROM audit {filter}"
    ))?;
    Ok(st
        .query_map(params![seq, limit], |r| {
            Ok(Entry {
                seq: r.get(0)?,
                ts_ms: r.get(1)?,
                actor_kind: r.get(2)?,
                actor_id: r.get(3)?,
                action: r.get(4)?,
                target: r.get(5)?,
                detail: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
            })
        })?
        .collect::<Result<_, _>>()?)
}

pub fn count(c: &Connection) -> anyhow::Result<i64> {
    Ok(c.query_row("SELECT COUNT(*) FROM audit", [], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};

    #[test]
    fn audit_is_append_only() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        record(&c, Who::SYSTEM, "x", "t", &serde_json::json!({})).unwrap();
        assert!(c.execute("UPDATE audit SET action='y'", []).is_err());
        assert!(c.execute("DELETE FROM audit", []).is_err());
        assert_eq!(count(&c).unwrap(), 1);
    }

    #[test]
    fn reads_forwards_and_backwards() {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        for a in ["a", "b", "c"] {
            record(&c, Who::SYSTEM, a, "t", &serde_json::json!({})).unwrap();
        }
        let actions = |v: Vec<Entry>| v.into_iter().map(|e| e.action).collect::<Vec<_>>();
        assert_eq!(actions(after(&c, 0, 10).unwrap()), ["a", "b", "c"]);
        assert_eq!(actions(before(&c, i64::MAX, 2).unwrap()), ["c", "b"]);
        let second = after(&c, 0, 10).unwrap()[1].seq;
        assert_eq!(actions(before(&c, second, 10).unwrap()), ["a"]);
    }
}
