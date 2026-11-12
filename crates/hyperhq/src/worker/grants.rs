//! Grants (org model spec §7): which secrets and connectors a department or project may use. A run
//! receives what its agent lists only if the task's department or project was granted it.

use std::collections::HashSet;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    /// `department` or `project`.
    pub scope: String,
    pub scope_id: String,
    /// `secret` or `connector`.
    pub kind: String,
    pub name: String,
}

pub fn list(c: &Connection) -> anyhow::Result<Vec<Grant>> {
    let mut st = c.prepare("SELECT scope, scope_id, kind, name FROM grants ORDER BY scope, scope_id, kind, name")?;
    Ok(st
        .query_map([], |r| {
            Ok(Grant {
                scope: r.get(0)?,
                scope_id: r.get(1)?,
                kind: r.get(2)?,
                name: r.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

/// Grants an existing secret or connector to an existing department or project.
pub fn add(c: &Connection, g: &Grant) -> anyhow::Result<()> {
    let exists = |table: &str, col: &str, v: &str| -> anyhow::Result<bool> {
        Ok(c.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {col}=?1)"),
            [v],
            |r| r.get(0),
        )?)
    };
    let scope_known = match g.scope.as_str() {
        "department" => exists("departments", "id", &g.scope_id)?,
        "project" => exists("projects", "id", &g.scope_id)?,
        _ => anyhow::bail!("scope is department or project"),
    };
    anyhow::ensure!(scope_known, "no {} {}", g.scope, g.scope_id);
    match g.kind.as_str() {
        "secret" => {
            anyhow::ensure!(exists("secrets", "name", &g.name)?, "no secret named {:?}", g.name);
            anyhow::ensure!(
                !super::secrets::worker_only(c, &g.name)?,
                "secret {} is for HyperHQ only",
                g.name
            );
        }
        "connector" => anyhow::ensure!(
            exists("connectors", "name", &g.name)?,
            "no connector named {:?}",
            g.name
        ),
        _ => anyhow::bail!("kind is secret or connector"),
    }
    c.execute(
        "INSERT OR IGNORE INTO grants(scope, scope_id, kind, name) VALUES(?1, ?2, ?3, ?4)",
        params![g.scope, g.scope_id, g.kind, g.name],
    )?;
    Ok(())
}

pub fn remove(c: &Connection, g: &Grant) -> anyhow::Result<bool> {
    Ok(c.execute(
        "DELETE FROM grants WHERE scope=?1 AND scope_id=?2 AND kind=?3 AND name=?4",
        params![g.scope, g.scope_id, g.kind, g.name],
    )? > 0)
}

/// What a run may receive of its agent's lists.
#[derive(Debug, Default)]
pub struct Granted {
    pub secrets: HashSet<String>,
    pub connectors: HashSet<String>,
}

/// The grants of the run's department and of its task's project. A connector the project lists
/// for every run counts as granted to the project, except for personal agents (see
/// `connectors::for_run`).
pub fn for_run(c: &Connection, run_id: &str) -> anyhow::Result<Granted> {
    let mut out = Granted::default();
    let mut st = c.prepare(
        "SELECT g.kind, g.name FROM runs r LEFT JOIN tasks t ON t.id=r.task_id
         JOIN grants g ON (g.scope='department' AND g.scope_id=r.department_id)
                       OR (g.scope='project' AND g.scope_id=t.project_id)
         WHERE r.id=?1
         UNION ALL
         SELECT 'connector', j.value FROM runs r JOIN tasks t ON t.id=r.task_id
         JOIN agents a ON a.id=r.agent_id AND a.owner_user_id IS NULL
         JOIN projects p ON p.id=t.project_id, json_each(p.connectors) j WHERE r.id=?1",
    )?;
    let rows = st.query_map([run_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (kind, name) = row?;
        if kind == "secret" {
            out.secrets.insert(name);
        } else {
            out.connectors.insert(name);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{COMPANY_MIGRATIONS, open_memory};
    use crate::worker::audit::Who;
    use crate::worker::departments::{self, DepartmentFields};
    use crate::worker::store::{self, AgentConfig};

    fn grant(scope: &str, id: &str, kind: &str, name: &str) -> Grant {
        Grant {
            scope: scope.into(),
            scope_id: id.into(),
            kind: kind.into(),
            name: name.into(),
        }
    }

    fn setup() -> (Connection, tempfile::TempDir, String) {
        let c = open_memory(COMPANY_MIGRATIONS).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let vault = crate::worker::secrets::Vault::open(&dir.path().join("k")).unwrap();
        for s in ["A", "B", "C", "MAIL_FROM"] {
            vault.put(&c, s, "v", Who::SYSTEM).unwrap();
        }
        for k in ["gh", "docs"] {
            c.execute(
                "INSERT INTO connectors(name, config, updated_ms) VALUES(?1, '{}', 0)",
                [k],
            )
            .unwrap();
        }
        let f = DepartmentFields {
            name: Some("Ops".into()),
            ..Default::default()
        };
        let ops = departments::save(&c, None, &f).unwrap().id;
        (c, dir, ops)
    }

    #[test]
    fn a_run_gets_department_and_project_grants() {
        let (c, _dir, ops) = setup();
        c.execute(
            "INSERT INTO projects(id, name, created_ms, department_id, connectors) VALUES('p', 'p', 0, ?1, '[\"docs\"]')",
            [&ops],
        )
        .unwrap();
        add(&c, &grant("department", &ops, "secret", "A")).unwrap();
        add(&c, &grant("project", "p", "secret", "B")).unwrap();
        add(&c, &grant("department", "general", "secret", "C")).unwrap();
        add(&c, &grant("department", &ops, "connector", "gh")).unwrap();
        // The agent is in General, the task in Ops: the task's department decides.
        let a = store::insert_agent(&c, "a", "m", "low", "p", &AgentConfig::default())
            .unwrap()
            .id;
        let t = store::insert_simple_task(&c, "t", "", Some(&a)).unwrap().id;
        c.execute(
            "UPDATE tasks SET department_id=?2, project_id='p' WHERE id=?1",
            params![t, ops],
        )
        .unwrap();
        let run = store::enqueue_run(&c, &a, &t, "x", 1, 0).unwrap().unwrap();
        store::mark_running(&c, &run).unwrap();
        let g = for_run(&c, &run).unwrap();
        assert_eq!(g.secrets, HashSet::from(["A".to_owned(), "B".to_owned()]));
        assert_eq!(g.connectors, HashSet::from(["gh".to_owned(), "docs".to_owned()]));
        // A personal agent needs a real grant: the project's own list does not count for it.
        c.execute("UPDATE agents SET owner_user_id='u' WHERE id=?1", [&a])
            .unwrap();
        assert_eq!(for_run(&c, &run).unwrap().connectors, HashSet::from(["gh".to_owned()]));
        // A chat has no task: the agent's department.
        c.execute(
            "INSERT INTO runs(id, agent_id, kind, trigger, status, not_before_ms, created_ms, department_id)
             VALUES('chat', ?1, 'chat', 'chat', 'running', 0, 0, 'general')",
            [&a],
        )
        .unwrap();
        let g = for_run(&c, "chat").unwrap();
        assert_eq!(g.secrets, HashSet::from(["C".to_owned()]));
        assert!(g.connectors.is_empty());
    }

    #[test]
    fn only_existing_things_are_granted() {
        let (c, _dir, ops) = setup();
        assert!(add(&c, &grant("department", &ops, "secret", "NOPE")).is_err());
        assert!(add(&c, &grant("department", &ops, "connector", "nope")).is_err());
        assert!(add(&c, &grant("department", &ops, "secret", "MAIL_FROM")).is_err());
        assert!(add(&c, &grant("department", "nope", "secret", "A")).is_err());
        assert!(add(&c, &grant("project", "nope", "secret", "A")).is_err());
        assert!(add(&c, &grant("company", "company", "secret", "A")).is_err());
        assert!(add(&c, &grant("department", &ops, "skill", "A")).is_err());
        let g = grant("department", &ops, "secret", "A");
        add(&c, &g).unwrap();
        add(&c, &g).unwrap();
        assert_eq!(list(&c).unwrap(), std::slice::from_ref(&g));
        assert!(remove(&c, &g).unwrap());
        assert!(!remove(&c, &g).unwrap());
    }

    #[test]
    fn merge_moves_grants_and_delete_drops_them() {
        let (c, dir, ops) = setup();
        let vault = crate::worker::secrets::Vault::open(&dir.path().join("k")).unwrap();
        let cred =
            crate::worker::credentials::add(&vault, &c, Some(&ops), "api_key", None, "sk-ops", Who::SYSTEM).unwrap();
        let key = crate::worker::credentials::secret_name(&cred.id);
        // A credential is the worker's to hand out: it is never granted.
        assert!(add(&c, &grant("department", &ops, "secret", &key)).is_err());
        add(&c, &grant("department", &ops, "secret", "A")).unwrap();
        add(&c, &grant("department", "general", "secret", "A")).unwrap();
        add(&c, &grant("department", &ops, "connector", "gh")).unwrap();
        c.execute(
            "INSERT INTO budgets(scope, scope_id, monthly_tokens) VALUES('department', ?1, 5)",
            [&ops],
        )
        .unwrap();
        departments::merge(&c, &ops, "general").unwrap();
        assert_eq!(
            list(&c).unwrap(),
            [
                grant("department", "general", "connector", "gh"),
                grant("department", "general", "secret", "A")
            ]
        );
        let budgets: i64 = c.query_row("SELECT COUNT(*) FROM budgets", [], |r| r.get(0)).unwrap();
        assert_eq!(budgets, 0, "the merged department's budget is gone");
        assert_eq!(
            vault.read(&c, &key, Who::SYSTEM).unwrap(),
            None,
            "and its Claude credentials"
        );
        // A deleted secret or connector takes its grants along.
        crate::worker::secrets::delete(&c, "A", Who::SYSTEM).unwrap();
        crate::worker::connectors::delete(&c, "gh").unwrap();
        assert!(list(&c).unwrap().is_empty());
    }
}
