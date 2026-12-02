//! Grants (org model spec §7). A secret reaches a run because it was granted to everyone, the
//! agent's department or the agent. A connector reaches a run if its agent lists it and the task's
//! department or project was granted it.

use std::collections::HashSet;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::audit::{self, Who};
use super::secrets;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    /// Secrets: `company`, `department` or `agent`. Connectors: `department` or `project`.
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

/// Grants an existing secret to everyone, a department or an agent, or an existing connector to a
/// department or project.
pub fn add(c: &Connection, g: &Grant) -> anyhow::Result<()> {
    let exists = |table: &str, col: &str, v: &str| -> anyhow::Result<bool> {
        Ok(c.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {col}=?1)"),
            [v],
            |r| r.get(0),
        )?)
    };
    let scope_known = match (g.kind.as_str(), g.scope.as_str()) {
        ("secret", "company") => g.scope_id == "company",
        ("secret" | "connector", "department") => exists("departments", "id", &g.scope_id)?,
        ("secret", "agent") => exists("agents", "id", &g.scope_id)?,
        ("connector", "project") => exists("projects", "id", &g.scope_id)?,
        ("secret", _) => anyhow::bail!("a secret goes to company, department or agent"),
        ("connector", _) => anyhow::bail!("a connector goes to department or project"),
        _ => anyhow::bail!("kind is secret or connector"),
    };
    anyhow::ensure!(scope_known, "no {} {}", g.scope, g.scope_id);
    if g.kind == "secret" {
        anyhow::ensure!(secrets::exists(c, &g.name)?, "no secret named {:?}", g.name);
        anyhow::ensure!(
            !secrets::worker_only(c, &g.name)?,
            "secret {} is for HyperHQ only",
            g.name
        );
    } else {
        anyhow::ensure!(
            exists("connectors", "name", &g.name)?,
            "no connector named {:?}",
            g.name
        );
    }
    c.execute(
        "INSERT OR IGNORE INTO grants(scope, scope_id, kind, name) VALUES(?1, ?2, ?3, ?4)",
        params![g.scope, g.scope_id, g.kind, g.name],
    )?;
    Ok(())
}

/// The names an admin's save of `new` over `old` grants to the agent: added ones `add` accepts.
pub fn newly_listed(c: &Connection, old: &[String], new: &[String]) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for name in new.iter().filter(|n| !old.contains(n)) {
        if secrets::exists(c, name)? && !secrets::worker_only(c, name)? {
            out.push(name.clone());
        }
    }
    Ok(out)
}

/// Follows an admin's change of an agent's `secrets:` list: an added name is granted to the agent,
/// a removed one loses that grant. Only the difference counts, so a name somebody else put on the
/// list earlier is never granted by a later save. Names `add` would refuse are skipped.
pub fn sync_agent_list(c: &Connection, agent_id: &str, old: &[String], new: &[String], who: Who) -> anyhow::Result<()> {
    let grant = |name: &String| Grant {
        scope: "agent".into(),
        scope_id: agent_id.into(),
        kind: "secret".into(),
        name: name.clone(),
    };
    for name in newly_listed(c, old, new)? {
        let g = grant(&name);
        add(c, &g)?;
        audit::record(c, who, "grant.add", &name, &serde_json::json!(g))?;
    }
    for name in old.iter().filter(|n| !new.contains(n)) {
        let g = grant(name);
        if remove(c, &g)? {
            audit::record(c, who, "grant.remove", name, &serde_json::json!(g))?;
        }
    }
    Ok(())
}

pub fn remove(c: &Connection, g: &Grant) -> anyhow::Result<bool> {
    Ok(c.execute(
        "DELETE FROM grants WHERE scope=?1 AND scope_id=?2 AND kind=?3 AND name=?4",
        params![g.scope, g.scope_id, g.kind, g.name],
    )? > 0)
}

/// What a run may receive.
#[derive(Debug, Default)]
pub struct Granted {
    /// Delivered whether or not the agent lists them.
    pub secrets: HashSet<String>,
    /// Delivered only if the agent (or its project) lists them.
    pub connectors: HashSet<String>,
}

/// Secrets: those granted to the agent, plus for company agents (not personal ones) those granted
/// to everyone and, in a task of the agent's own department, to that department.
/// Connectors: the grants of the run's department and of its task's project. A connector the
/// project lists for every run counts as granted to the project, except for personal agents (see
/// `connectors::for_run`).
pub fn for_run(c: &Connection, run_id: &str) -> anyhow::Result<Granted> {
    let secrets = names(
        c,
        "SELECT g.name FROM runs r JOIN agents a ON a.id=r.agent_id
         JOIN grants g ON g.kind='secret' AND (
             (g.scope='agent' AND g.scope_id=a.id)
             OR (a.owner_user_id IS NULL AND (g.scope='company'
                 OR (g.scope='department' AND g.scope_id=a.department_id AND g.scope_id=r.department_id
                     AND r.task_id IS NOT NULL))))
         WHERE r.id=?1",
        run_id,
    )?;
    let connectors = names(
        c,
        "SELECT g.name FROM runs r LEFT JOIN tasks t ON t.id=r.task_id
         JOIN grants g ON g.kind='connector' AND ((g.scope='department' AND g.scope_id=r.department_id)
                                               OR (g.scope='project' AND g.scope_id=t.project_id))
         WHERE r.id=?1
         UNION ALL
         SELECT j.value FROM runs r JOIN tasks t ON t.id=r.task_id
         JOIN agents a ON a.id=r.agent_id AND a.owner_user_id IS NULL
         JOIN projects p ON p.id=t.project_id, json_each(p.connectors) j WHERE r.id=?1",
        run_id,
    )?;
    Ok(Granted { secrets, connectors })
}

/// The secrets that reach the agent in at least one kind of run (task or chat).
pub fn reaching(c: &Connection, agent_id: &str) -> anyhow::Result<HashSet<String>> {
    names(
        c,
        "SELECT g.name FROM agents a
         JOIN grants g ON g.kind='secret' AND (
             (g.scope='agent' AND g.scope_id=a.id)
             OR (a.owner_user_id IS NULL AND (g.scope='company'
                 OR (g.scope='department' AND g.scope_id=a.department_id))))
         WHERE a.id=?1",
        agent_id,
    )
}

fn names(c: &Connection, sql: &str, id: &str) -> anyhow::Result<HashSet<String>> {
    let mut st = c.prepare(sql)?;
    Ok(st.query_map([id], |r| r.get(0))?.collect::<Result<_, _>>()?)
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

    fn secrets_of(c: &Connection, run: &str) -> Vec<String> {
        let mut s: Vec<String> = for_run(c, run).unwrap().secrets.into_iter().collect();
        s.sort();
        s
    }

    #[test]
    fn each_scope_delivers_to_its_own_runs_only() {
        let (c, dir, ops) = setup();
        let vault = crate::worker::secrets::Vault::open(&dir.path().join("k")).unwrap();
        vault.put(&c, "D", "v", Who::SYSTEM).unwrap();
        c.execute(
            "INSERT INTO projects(id, name, created_ms, department_id, connectors) VALUES('p', 'p', 0, ?1, '[\"docs\"]')",
            [&ops],
        )
        .unwrap();
        let a = store::insert_agent(&c, "a", "m", "low", "p", &AgentConfig::default())
            .unwrap()
            .id;
        let other = store::insert_agent(&c, "b", "m", "low", "p", &AgentConfig::default())
            .unwrap()
            .id;
        add(&c, &grant("company", "company", "secret", "A")).unwrap();
        add(&c, &grant("department", "general", "secret", "B")).unwrap();
        add(&c, &grant("agent", &a, "secret", "C")).unwrap();
        add(&c, &grant("department", &ops, "secret", "D")).unwrap();
        add(&c, &grant("department", &ops, "connector", "gh")).unwrap();
        let run_in = |dept: &str| {
            let t = store::insert_simple_task(&c, "t", "", Some(&a)).unwrap().id;
            c.execute(
                "UPDATE tasks SET department_id=?2, project_id=IIF(?2='general', NULL, 'p') WHERE id=?1",
                params![t, dept],
            )
            .unwrap();
            let run = store::enqueue_run(&c, &a, &t, "x", 1, 0).unwrap().unwrap();
            store::mark_running(&c, &run).unwrap();
            run
        };
        // The agent is in General: a task of its own department gets all three scopes.
        let own = run_in("general");
        assert_eq!(secrets_of(&c, &own), ["A", "B", "C"]);
        // A task of Ops: neither General's secrets nor those of Ops, which the agent is not in.
        let run = run_in(&ops);
        assert_eq!(secrets_of(&c, &run), ["A", "C"]);
        // Connectors still follow the task's department and project.
        let g = for_run(&c, &run).unwrap();
        assert_eq!(g.connectors, HashSet::from(["gh".to_owned(), "docs".to_owned()]));
        // A chat has no task: no department secrets.
        c.execute(
            "INSERT INTO runs(id, agent_id, kind, trigger, status, not_before_ms, created_ms, department_id)
             VALUES('chat', ?1, 'chat', 'chat', 'running', 0, 0, 'general')",
            [&a],
        )
        .unwrap();
        assert_eq!(secrets_of(&c, "chat"), ["A", "C"]);
        assert!(for_run(&c, "chat").unwrap().connectors.is_empty());
        assert_eq!(reaching(&c, &a).unwrap().len(), 3);
        assert_eq!(reaching(&c, &other).unwrap().len(), 2, "not the first agent's own");
        // A personal agent gets only what was granted to it, and needs a real connector grant.
        c.execute("UPDATE agents SET owner_user_id='u' WHERE id=?1", [&a])
            .unwrap();
        assert_eq!(secrets_of(&c, &own), ["C"]);
        assert_eq!(secrets_of(&c, "chat"), ["C"]);
        assert_eq!(reaching(&c, &a).unwrap(), HashSet::from(["C".to_owned()]));
        assert_eq!(for_run(&c, &run).unwrap().connectors, HashSet::from(["gh".to_owned()]));
    }

    #[test]
    fn only_existing_things_are_granted() {
        let (c, _dir, ops) = setup();
        let a = store::insert_agent(&c, "a", "m", "low", "p", &AgentConfig::default())
            .unwrap()
            .id;
        assert!(add(&c, &grant("department", &ops, "secret", "NOPE")).is_err());
        assert!(add(&c, &grant("department", &ops, "connector", "nope")).is_err());
        assert!(add(&c, &grant("department", &ops, "secret", "MAIL_FROM")).is_err());
        assert!(add(&c, &grant("department", "nope", "secret", "A")).is_err());
        assert!(add(&c, &grant("agent", "nope", "secret", "A")).is_err());
        assert!(add(&c, &grant("company", "nope", "secret", "A")).is_err());
        // Each kind has its own scopes.
        c.execute(
            "INSERT INTO projects(id, name, created_ms, department_id) VALUES('p', 'p', 0, ?1)",
            [&ops],
        )
        .unwrap();
        assert!(add(&c, &grant("project", "p", "secret", "A")).is_err());
        assert!(add(&c, &grant("company", "company", "connector", "gh")).is_err());
        assert!(add(&c, &grant("agent", &a, "connector", "gh")).is_err());
        assert!(add(&c, &grant("department", &ops, "skill", "A")).is_err());
        add(&c, &grant("company", "company", "secret", "A")).unwrap();
        add(&c, &grant("agent", &a, "secret", "A")).unwrap();
        add(&c, &grant("project", "p", "connector", "gh")).unwrap();
        let g = grant("department", &ops, "secret", "A");
        add(&c, &g).unwrap();
        add(&c, &g).unwrap();
        assert_eq!(list(&c).unwrap().len(), 4);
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
        add(&c, &grant("department", &ops, "secret", "B")).unwrap();
        add(&c, &grant("company", "company", "secret", "A")).unwrap();
        let a = store::insert_agent(&c, "a", "m", "low", "p", &AgentConfig::default())
            .unwrap()
            .id;
        add(&c, &grant("agent", &a, "secret", "A")).unwrap();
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
                grant("agent", &a, "secret", "A"),
                grant("company", "company", "secret", "A"),
                grant("department", "general", "connector", "gh"),
                grant("department", "general", "secret", "A"),
                grant("department", "general", "secret", "B")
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
        crate::worker::secrets::delete(&c, "B", Who::SYSTEM).unwrap();
        crate::worker::connectors::delete(&c, "gh").unwrap();
        assert!(list(&c).unwrap().is_empty());
    }
}
